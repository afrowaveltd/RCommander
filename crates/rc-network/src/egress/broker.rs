//! The shared egress broker: one place where a network request becomes allowed.
//!
//! Research fetches and downloads ask this broker before they open a socket.
//! The broker is the shared authorization boundary for future research and MCP
//! integrations. It checks four things in order:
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
//! Identity, policy, origin and budget are checked before name resolution.
//! After DNS, a single live grant must cover every address. Dispatch rechecks
//! the caller and grant revision. The fixtures check these boundaries with a
//! counting resolver and local sockets.
//!
//! A successful proxy connection is never evidence of authorization. The proxy is
//! the physical hop; the logical destination above is what was authorized, and a
//! pinned HTTPS name uses a numeric CONNECT tunnel. Proxy DNS for pinned names
//! remains forbidden.

use super::WebOperation;
use super::address::{self, AddressRefusal, Zone};
use super::destination::{DestinationError, Host, LogicalDestination, OriginScope, Scheme};
use super::grant::{EgressGrant, GrantError, GrantExhausted, GrantState, GrantSummary};
use crate::dns::{ResolveError, Resolver};
use crate::http::{
    AddressScope, Budget, Client, HttpError, HttpErrorKind, LineAction, PhaseTimeouts,
    ProxySettings, RequestOptions, Response, ResponseHead, ResponseStream, Scope, StreamControl,
    Target,
};
use crate::proxy::Environment;
use rc_core::audit::{AuditLog, Verdict};
use rc_core::policy::{Decision, Destination, Operation, Policy, Request};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Largest note kept in an audit record, so one long message cannot flood the log.
const NOTE_LIMIT: usize = 400;

/// Deepest path an approval may name.
const MAX_ORIGINS: usize = 64;

/// How long one owner-approved inference grant stays usable.
///
/// Public so the interface that asks for the approval can state the same number it
/// is about to enforce instead of a hand-copied one.
pub const INFERENCE_GRANT_SECONDS: i64 = 1800;

/// Deadline for one approved inference exchange.
pub const INFERENCE_EXCHANGE_SECONDS: u64 = 120;

/// Total response budget of one owner-approved inference grant.
pub const INFERENCE_GRANT_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum serialized JSON body in a reviewed inference request by default.
pub const INFERENCE_REQUEST_BYTES: usize = 64 * 1024;

/// Finite upper bound for an owner-approved larger reviewed inference body.
///
/// A reviewed run may approve the exact size of one request or a bounded analysis up to
/// this ceiling. It is not a general network limit and applies only to `InferenceAccess`
/// grants; ordinary tools and egress operations keep their own limits.
pub const INFERENCE_MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;

/// Total outbound request budget of one owner-approved inference grant.
pub const INFERENCE_GRANT_REQUEST_BYTES: u64 = 128 * 1024 * 1024;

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
    inference: Option<(String, LogicalDestination)>,
}

impl CallerScope {
    pub fn new(origin: impl Into<String>) -> Self {
        CallerScope {
            origin: origin.into(),
            task: None,
            role: None,
            operations: BTreeSet::new(),
            inference: None,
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
    method: Method,
    destination: LogicalDestination,
    timeout: Duration,
    response_bytes: u64,
    request_bytes: usize,
    purpose: String,
    phase_timeouts: PhaseTimeouts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Get,
    JsonPost,
}

impl Method {
    fn name(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::JsonPost => "POST",
        }
    }
}

impl EgressRequest {
    /// Build a request for `url`, with the transport defaults.
    pub fn parse(operation: WebOperation, url: &str) -> Result<Self, DestinationError> {
        let destination = LogicalDestination::parse(url)?;
        Ok(Self::for_destination(operation, destination))
    }

    /// Build a request for an already normalized destination.
    pub fn for_destination(operation: WebOperation, destination: LogicalDestination) -> Self {
        EgressRequest {
            operation,
            method: if matches!(operation, WebOperation::Mcp | WebOperation::Inference) {
                Method::JsonPost
            } else {
                Method::Get
            },
            destination,
            timeout: Duration::from_secs(20),
            response_bytes: 4 * 1024 * 1024,
            request_bytes: 64 * 1024,
            purpose: operation.default_purpose().to_string(),
            phase_timeouts: PhaseTimeouts::default(),
        }
    }

    /// Request a JSON POST. This method is eligible only for search, which
    /// already requires policy permission to publish the query.
    pub fn with_json_post(mut self) -> Self {
        self.method = Method::JsonPost;
        self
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

    /// Configure separate monotonic phase ceilings for this request.
    pub fn with_phase_timeouts(mut self, timeouts: PhaseTimeouts) -> Self {
        self.phase_timeouts = timeouts;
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
    /// The grant changed since the request was authorized.
    GrantChanged { id: String },
    /// The method does not match the authorization or operation.
    MethodDenied,
    /// The caller cancelled before the request was reserved.
    Cancelled,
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
            DenialReason::GrantChanged { .. } => "egress.deny.grant_changed",
            DenialReason::MethodDenied => "egress.deny.method",
            DenialReason::Cancelled => "egress.cancelled",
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
            DenialReason::UnknownCaller
            | DenialReason::CallerNotPermitted { .. }
            | DenialReason::MethodDenied
            | DenialReason::Cancelled => Remedy::Stop,
            DenialReason::OriginDenied { .. }
            | DenialReason::NoGrant
            | DenialReason::GrantExpired { .. }
            | DenialReason::GrantRevoked { .. }
            | DenialReason::GrantChanged { .. }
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
            DenialReason::GrantChanged { id } => {
                write!(f, "the approval “{id}” changed and must be checked again")
            }
            DenialReason::MethodDenied => {
                f.write_str("the HTTP method is outside the approved request")
            }
            DenialReason::Cancelled => {
                f.write_str("the request was cancelled before authorization")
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
    /// Live authorization refused the request before dispatch.
    Denied(EgressDenial),
    /// The transport refused or failed.
    Transport(HttpError),
    /// The authorized scope could not be turned into a transport target.
    Unavailable(String),
    /// A redirect was answered instead of a document, and following it would need
    /// a fresh authorization. `location` is the sanitized evidence form;
    /// `target` carries the exact location (query included but redacted in
    /// `Debug`) for the explicit follow-up authorization, never for logs.
    Redirect {
        location: String,
        target: Option<crate::http::RedirectTarget>,
    },
}

impl EgressError {
    pub fn code(&self) -> &str {
        match self {
            EgressError::Denied(denial) => denial.code(),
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

    /// Exact redirect target for an explicit follow-up authorization.
    ///
    /// Never log or persist this value: signed CDN redirects carry credentials
    /// in the query string. `Debug` and `Display` of this error stay sanitized.
    pub fn redirect_target(&self) -> Option<&str> {
        match self {
            EgressError::Redirect { target, .. } => target.as_ref().map(|value| value.as_str()),
            _ => None,
        }
    }
}

impl std::fmt::Display for EgressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EgressError::Denied(denial) => denial.fmt(f),
            EgressError::Transport(error) => f.write_str(&error.to_string()),
            EgressError::Unavailable(message) => f.write_str(message),
            EgressError::Redirect { location, .. } => {
                write!(f, "the server redirected to {location}")
            }
        }
    }
}

impl std::error::Error for EgressError {}

/// In-memory evidence for rechecking access to a result of a brokered request.
/// A successful recheck permits reuse of that result without reserving a new
/// request. This value cannot be used to open a connection.
#[derive(Clone)]
pub struct EgressAccess {
    broker: Weak<Mutex<Inner>>,
    session: CallerSession,
    request: EgressRequest,
    grant_index: usize,
    grant_revision: u64,
}

/// Local effects of a staged download, checked separately from network access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadEffect {
    Create,
    Replace,
}

impl std::fmt::Debug for EgressAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EgressAccess").finish_non_exhaustive()
    }
}

/// A reviewed, bounded inference session bound to one exact POST endpoint.
pub struct InferenceAccess {
    broker: Arc<EgressBroker>,
    session: CallerSession,
    grant: String,
    destination: LogicalDestination,
    model: String,
    max_request_bytes: usize,
}

impl InferenceAccess {
    pub fn destination(&self) -> &LogicalDestination {
        &self.destination
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// Owner-approved maximum serialized JSON body size for this inference access.
    pub fn request_bytes_limit(&self) -> usize {
        self.max_request_bytes
    }

    pub fn revoke(&self) {
        self.broker.revoke(&self.grant);
        self.broker.end_session(&self.session);
    }

    /// Check whether another exchange can be started without reserving quota or doing I/O.
    pub fn can_continue(&self) -> bool {
        let inner = lock(&self.broker.inner);
        let now = (inner.clock)();
        let request = self.request_with_body(self.max_request_bytes);
        check_caller_policy(&inner, &self.session, &request, now).is_ok()
            && select_grants(&inner, &self.session, &request, now).is_ok_and(|indices| {
                indices.into_iter().any(|index| {
                    let state = &inner.grants[index];
                    let budget = grant_budget(&state.grant, &request);
                    state.check_budget(budget.response_bytes as u64).is_ok()
                        && state
                            .check_request_budget(budget.request_bytes as u64)
                            .is_ok()
                })
            })
    }

    fn request_with_body(&self, body_bytes: usize) -> EgressRequest {
        // The HTTP transport budget includes the request target as well as the body;
        // the owner approved a serialized body limit, so add the exact target length
        // here and keep the grant's own per-request ceiling equal to the same sum.
        let target_bytes = self.destination.request_target().len();
        EgressRequest::for_destination(WebOperation::Inference, self.destination.clone())
            .with_timeout(Duration::from_secs(120))
            .with_response_limit(2 * 1024 * 1024)
            .with_request_limit(body_bytes.saturating_add(target_bytes))
    }

    pub fn post<'a>(
        &self,
        proxy: ProxySettings,
        control: &'a StreamControl,
        body: &str,
        options: &RequestOptions,
    ) -> Result<EgressResponse<'a>, EgressError> {
        if body.len() > self.max_request_bytes
            || body.len() > INFERENCE_MAX_REQUEST_BYTES
            || !serde_json::from_str::<serde_json::Value>(body).is_ok_and(|value| {
                value.get("model").and_then(serde_json::Value::as_str) == Some(self.model.as_str())
                    && value.get("tools").is_none()
            })
        {
            return Err(EgressError::Unavailable(
                "inference body exceeds or differs from the reviewed scope".into(),
            ));
        }
        self.broker
            .authorize_controlled(&self.session, self.request_with_body(body.len()), control)
            .map_err(EgressError::Denied)?
            .open(proxy, None, control, Method::JsonPost, Some(body), options)
    }
}

impl Drop for InferenceAccess {
    fn drop(&mut self) {
        self.revoke();
    }
}

/// A one-use reservation bound to a caller, request and grant revision.
///
/// Executing it consumes the permit, including on error. The transport stays
/// inside the broker, so there is no API for substituting a URL or reusing it.
///
/// ```compile_fail
/// use rc_network::egress::AuthorizedEgress;
/// use rc_network::http::{ProxySettings, StreamControl};
/// fn retry(permit: AuthorizedEgress, control: &StreamControl) {
///     let _ = permit.get(ProxySettings::Direct, control);
///     let _ = permit.get(ProxySettings::Direct, control);
/// }
/// ```
pub struct AuthorizedEgress {
    inner: Arc<Mutex<Inner>>,
    session: CallerSession,
    request: EgressRequest,
    grant_index: usize,
    grant_revision: u64,
    addresses: Vec<IpAddr>,
    budget: Budget,
    origin: String,
    active: Option<u64>,
    settled: bool,
}

impl std::fmt::Debug for AuthorizedEgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizedEgress")
            .field(
                "destination",
                &sanitize_for_evidence(&self.destination().normalized()),
            )
            .field("addresses", &self.addresses)
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

impl AuthorizedEgress {
    pub fn destination(&self) -> &LogicalDestination {
        self.request.destination()
    }

    pub fn addresses(&self) -> &[IpAddr] {
        &self.addresses
    }

    pub fn grant_id(&self) -> String {
        lock(&self.inner).grants[self.grant_index].grant.id.clone()
    }

    /// Capture the binding before consuming the permit. Cache consumers keep
    /// this only alongside a result they actually received from the exchange.
    pub fn access(&self) -> EgressAccess {
        EgressAccess {
            broker: Arc::downgrade(&self.inner),
            session: self.session.clone(),
            request: self.request.clone(),
            grant_index: self.grant_index,
            grant_revision: self.grant_revision,
        }
    }

    pub fn budget(&self) -> Budget {
        self.budget
    }

    pub fn get(
        self,
        proxy: ProxySettings,
        control: &StreamControl,
    ) -> Result<Response, EgressError> {
        self.get_with_environment(proxy, None, control)
    }

    pub fn get_with_environment(
        self,
        proxy: ProxySettings,
        environment: Option<Environment>,
        control: &StreamControl,
    ) -> Result<Response, EgressError> {
        self.get_stream(proxy, environment, control)?.complete()
    }

    pub fn post_json(
        self,
        proxy: ProxySettings,
        body: &str,
        control: &StreamControl,
    ) -> Result<Response, EgressError> {
        self.post_json_with_environment(proxy, None, body, control)
    }

    /// Perform the approved POST using a fixed proxy environment when supplied.
    pub fn post_json_with_environment(
        self,
        proxy: ProxySettings,
        environment: Option<Environment>,
        body: &str,
        control: &StreamControl,
    ) -> Result<Response, EgressError> {
        self.open(
            proxy,
            environment,
            control,
            Method::JsonPost,
            Some(body),
            &RequestOptions::new(),
        )?
        .complete()
    }

    /// Send one MCP exchange with adapter-supplied protocol headers.
    pub fn post_mcp<'a>(
        self,
        proxy: ProxySettings,
        control: &'a StreamControl,
        body: &str,
        options: &RequestOptions,
    ) -> Result<EgressResponse<'a>, EgressError> {
        if self.request.operation != WebOperation::Mcp {
            return Err(EgressError::Denied(denial(
                DenialReason::MethodDenied,
                self.request.operation.name(),
                self.destination().normalized(),
            )));
        }
        self.open(proxy, None, control, Method::JsonPost, Some(body), options)
    }

    /// Send one GET with adapter-supplied request headers.
    ///
    /// The method, destination, caller and grant revision are the ones the permit
    /// was issued for; `options` can only add headers the transport does not own.
    /// A GET carries no body, so this cannot be used to publish one.
    pub fn get_request<'a>(
        self,
        proxy: ProxySettings,
        environment: Option<Environment>,
        control: &'a StreamControl,
        options: &RequestOptions,
    ) -> Result<EgressResponse<'a>, EgressError> {
        self.open(proxy, environment, control, Method::Get, None, options)
    }

    /// Complete a raw relay that was dispatched outside the HTTP transport.
    ///
    /// The permit was reserved by [`EgressBroker::authorize`]; the gateway
    /// counts the bytes it actually relayed and reports them here so grant
    /// budgets and the audit trail reflect the real exchange. A relay that
    /// exceeds its reserved request or response budget is refused and settled
    /// at the reservation ceiling.
    pub fn finish_relay(
        mut self,
        status: Option<u16>,
        response_bytes: u64,
        request_bytes: u64,
    ) -> Result<(), EgressError> {
        let max_response = self.budget.response_bytes as u64;
        let max_request = self.budget.request_bytes as u64;
        if response_bytes > max_response || request_bytes > max_request {
            let error = EgressError::Transport(HttpError::classified(
                HttpErrorKind::Budget,
                "the relayed exchange exceeded its authorized budget",
            ));
            let _ = self.finish::<()>(status, response_bytes.min(max_response), Err(error));
            return Err(EgressError::Transport(HttpError::classified(
                HttpErrorKind::Budget,
                "the relayed exchange exceeded its authorized budget",
            )));
        }
        self.finish(status, response_bytes, Ok(()))
    }

    pub fn get_stream<'a>(
        self,
        proxy: ProxySettings,
        environment: Option<Environment>,
        control: &'a StreamControl,
    ) -> Result<EgressResponse<'a>, EgressError> {
        self.open(
            proxy,
            environment,
            control,
            Method::Get,
            None,
            &RequestOptions::new(),
        )
    }

    fn client(
        &self,
        proxy: ProxySettings,
        environment: Option<Environment>,
    ) -> Result<Client, EgressError> {
        let destination = self.destination();
        let target = Target::parse(&format!(
            "{}://{}",
            destination.scheme().as_str(),
            destination.origin_authority()
        ))
        .map_err(|error| EgressError::Unavailable(error.to_string()))?;
        let scope = Scope::authorize(
            target,
            AddressScope::Pinned(self.addresses.clone()),
            |target| {
                target.host == destination.host().as_str()
                    && target.port == destination.port()
                    && target.is_tls() == destination.is_tls()
            },
        )
        .map_err(EgressError::Transport)?;
        let resolver = lock(&self.inner).resolver.clone();
        let client = Client::new(scope, proxy).with_resolver(resolver);
        Ok(match environment {
            Some(environment) => client.with_environment(environment),
            None => client,
        })
    }

    fn open<'a>(
        mut self,
        proxy: ProxySettings,
        environment: Option<Environment>,
        control: &'a StreamControl,
        method: Method,
        body: Option<&str>,
        options: &RequestOptions,
    ) -> Result<EgressResponse<'a>, EgressError> {
        let result = self.begin(method, control).and_then(|()| {
            self.client(proxy, environment)?
                .send(
                    method.name(),
                    &self.destination().request_target(),
                    body,
                    options,
                    self.budget,
                    control,
                )
                .map_err(exchange_error)
        });
        let stream = match result {
            Ok(stream) => stream,
            Err(error) => return self.finish(None, 0, Err(error)),
        };
        Ok(EgressResponse {
            stream,
            permit: self,
            control,
        })
    }

    fn begin(&mut self, method: Method, control: &StreamControl) -> Result<(), EgressError> {
        let mut inner = lock(&self.inner);
        let result = if self.request.method != method {
            Err(DenialReason::MethodDenied)
        } else {
            recheck_binding(
                &inner,
                &self.session,
                &self.request,
                self.grant_index,
                self.grant_revision,
            )
        };
        result.map_err(|reason| {
            EgressError::Denied(denial(
                reason,
                self.request.operation.name(),
                self.destination().normalized(),
            ))
        })?;
        let id = inner.next_handle();
        inner.active.insert(
            id,
            ActiveExchange {
                session: self.session.handle,
                grant_index: self.grant_index,
                control: control.clone(),
            },
        );
        self.active = Some(id);
        Ok(())
    }

    fn finish<T>(
        &mut self,
        status: Option<u16>,
        bytes: u64,
        mut result: Result<T, EgressError>,
    ) -> Result<T, EgressError> {
        let shared = self.inner.clone();
        let mut inner = lock(&shared);
        if self
            .active
            .and_then(|id| inner.active.get(&id))
            .is_some_and(|active| active.control.is_cancelled())
        {
            result = Err(cancelled_exchange());
        }
        let error = result.as_ref().err();
        let request_bytes = self.budget.request_bytes as u64;
        self.settle(
            &mut inner,
            status,
            bytes,
            request_bytes,
            error.map(EgressError::code),
            error.map_or("", redirect_target),
        );
        result
    }

    fn settle(
        &mut self,
        inner: &mut Inner,
        status: Option<u16>,
        bytes: u64,
        request_bytes: u64,
        error: Option<&str>,
        redirect: &str,
    ) {
        if self.settled {
            // Settlement is exactly-once by construction. The guard is here so a
            // future internal caller cannot release another exchange's reserved
            // bytes or count the same transfer twice: charging twice would be a
            // budget error in the caller's favour, so it is refused silently
            // rather than asserted.
            return;
        }
        self.settled = true;
        if let Some(id) = self.active.take() {
            inner.active.remove(&id);
        }
        let state = &mut inner.grants[self.grant_index];
        state.settle_with_request(
            self.budget.response_bytes as u64,
            bytes,
            self.budget.request_bytes as u64,
            request_bytes,
        );
        let status = status.map_or_else(
            || "no-response".to_string(),
            |status| format!("status={status}"),
        );
        let note = format!(
            "grant={} operation={} method={} {status} bytes={bytes} {} {redirect}",
            state.grant.id,
            self.request.operation.name(),
            self.request.method.name(),
            error.unwrap_or("completed"),
        );
        inner.record(
            &self.origin,
            "request",
            &self.destination().normalized(),
            &address_list(&self.addresses),
            if error.is_some() {
                Verdict::Refused
            } else {
                Verdict::Approved
            },
            note.trim_end(),
        );
    }
}

impl Drop for AuthorizedEgress {
    fn drop(&mut self) {
        if !self.settled {
            // An unused permit has no body. An abandoned dispatched exchange
            // may have buffered unread data or unwound in a consumer callback.
            let dispatched = self.active.is_some();
            let bytes = if dispatched {
                self.budget.response_bytes as u64
            } else {
                0
            };
            let request_bytes = if dispatched {
                self.budget.request_bytes as u64
            } else {
                0
            };
            let shared = self.inner.clone();
            self.settle(
                &mut lock(&shared),
                None,
                bytes,
                request_bytes,
                Some("egress.abandoned"),
                "",
            );
        }
    }
}

/// A single brokered response. Dropping it closes the stream and settles its
/// reservation. Reading it consumes the response and applies the reserved limit.
pub struct EgressResponse<'a> {
    stream: ResponseStream<'a>,
    permit: AuthorizedEgress,
    control: &'a StreamControl,
}

impl EgressResponse<'_> {
    pub fn head(&self) -> ResponseHead {
        self.stream.head()
    }

    fn complete(self) -> Result<Response, EgressError> {
        self.complete_limited(usize::MAX)
    }

    pub fn complete_limited(self, limit: usize) -> Result<Response, EgressError> {
        let Self {
            stream, mut permit, ..
        } = self;
        let status = stream.status();
        let limit = permit
            .budget
            .response_bytes
            .min(Budget::new(permit.budget.timeout).response_bytes)
            .min(limit);
        let mut bytes = 0;
        let result = stream
            .complete_observed(limit, |count| bytes += count as u64)
            .map_err(exchange_error);
        permit.finish(Some(status), bytes, result)
    }

    pub fn for_each_line(
        self,
        sink: &mut dyn FnMut(&str) -> Result<LineAction, HttpError>,
    ) -> Result<(), EgressError> {
        let Self {
            mut stream,
            mut permit,
            control,
        } = self;
        let status = stream.status();
        let mut bytes = 0;
        let result = stream.for_each_line_observed(
            permit.budget.response_bytes,
            &mut |count| bytes += count as u64,
            &mut |line| {
                if control.is_cancelled() {
                    return Err(cancelled_http_request());
                }
                sink(line)
            },
        );
        let result = stream.check_completion(result).map_err(exchange_error);
        drop(stream);
        permit.finish(Some(status), bytes, result)
    }

    pub fn for_each_chunk(
        self,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), HttpError>,
    ) -> Result<(), EgressError> {
        let Self {
            mut stream,
            mut permit,
            control,
        } = self;
        let status = stream.status();
        let mut bytes = 0;
        let result = stream.for_each_chunk(permit.budget.response_bytes, &mut |chunk| {
            bytes += chunk.len() as u64;
            if control.is_cancelled() {
                return Err(cancelled_http_request());
            }
            sink(chunk).map(|()| LineAction::Continue)
        });
        let result = stream.check_completion(result).map_err(exchange_error);
        drop(stream);
        permit.finish(Some(status), bytes, result)
    }
}

fn cancelled_http_request() -> HttpError {
    HttpError::classified(HttpErrorKind::Cancelled, "HTTP request cancelled")
}

fn cancelled_exchange() -> EgressError {
    EgressError::Transport(cancelled_http_request())
}

fn exchange_error(mut error: HttpError) -> EgressError {
    if let Some(location) = error.redirect.take() {
        EgressError::Redirect {
            location,
            target: error.redirect_target.take(),
        }
    } else {
        EgressError::Transport(error)
    }
}

fn redirect_target(error: &EgressError) -> &str {
    match error {
        EgressError::Redirect { location, .. } => location,
        _ => "",
    }
}

fn address_list(addresses: &[IpAddr]) -> String {
    addresses
        .iter()
        .take(8)
        .map(IpAddr::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

struct Inner {
    policy: Arc<Policy>,
    grants: Vec<GrantState>,
    sessions: BTreeMap<u64, CallerScope>,
    active: BTreeMap<u64, ActiveExchange>,
    audit: Option<rc_core::audit::SharedAudit>,
    resolver: Arc<dyn Resolver>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    next_handle: u64,
}

struct ActiveExchange {
    session: u64,
    grant_index: usize,
    control: StreamControl,
}

impl Inner {
    fn next_handle(&mut self) -> u64 {
        let handle = self.next_handle;
        self.next_handle = handle.wrapping_add(1).max(1);
        handle
    }

    fn cancel_active(&self, matches: impl Fn(&ActiveExchange) -> bool) {
        for exchange in self.active.values().filter(|exchange| matches(exchange)) {
            exchange.control.cancel();
        }
    }

    fn refuse(
        &mut self,
        session: &CallerSession,
        request: &EgressRequest,
        reason: DenialReason,
    ) -> EgressDenial {
        let origin = self
            .sessions
            .get(&session.handle)
            .map_or("unknown", |scope| scope.origin.as_str())
            .to_owned();
        let verdict = if matches!(reason, DenialReason::ApprovalRequired { .. }) {
            Verdict::NeedsApproval
        } else {
            Verdict::Denied
        };
        let denial = denial(
            reason,
            request.operation.name(),
            request.destination.normalized(),
        );
        self.record(
            &origin,
            denial.operation,
            &denial.destination,
            "",
            verdict,
            &denial.reason.to_string(),
        );
        denial
    }

    fn record(
        &mut self,
        origin: &str,
        operation: &str,
        target: &str,
        destination: &str,
        verdict: Verdict,
        note: &str,
    ) {
        if let Some(audit) = self.audit.as_ref() {
            let note = truncate(note, NOTE_LIMIT);
            let target = sanitize_for_evidence(target);
            let mut audit = audit
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = audit.record(origin, operation, &target, destination, verdict, &note);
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
                active: BTreeMap::new(),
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
        self.with_shared_audit(rc_core::audit::shared(audit))
    }

    /// Record evidence in a trail shared with the caller's own policy engine.
    ///
    /// One shared trail keeps one hash chain: the local decision and the exchange it
    /// permitted land in the same verified log instead of two files.
    pub fn with_shared_audit(self, audit: rc_core::audit::SharedAudit) -> Self {
        self.set_shared_audit(audit);
        self
    }

    pub fn set_shared_audit(&self, audit: rc_core::audit::SharedAudit) {
        lock(&self.inner).audit = Some(audit);
    }

    /// Apply the trusted owner's policy to current and future sessions.
    /// Preserve grant revocations and usage counters across policy edits.
    pub fn update_policy(&self, policy: &Policy) {
        let mut inner = lock(&self.inner);
        if inner.policy.as_ref() != policy {
            inner.policy = Arc::new(policy.clone());
            inner.cancel_active(|_| true);
        }
    }

    /// Supply a fixed clock, which is how expiry is tested without waiting.
    pub fn with_clock(self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        lock(&self.inner).clock = clock;
        self
    }

    /// Admit a caller. The runtime calls this; a caller never calls it for itself.
    pub fn admit(&self, scope: CallerScope) -> CallerSession {
        let mut inner = lock(&self.inner);
        let handle = inner.next_handle();
        inner.sessions.insert(handle, scope);
        CallerSession { handle }
    }

    /// Check whether an exact inference destination may be offered for owner approval.
    pub fn check_inference(&self, destination: &LogicalDestination) -> Result<(), EgressError> {
        validate_inference_destination(destination)?;
        let inner = lock(&self.inner);
        let request = inference_policy_request(destination);
        inference_policy(&inner.policy, request, (inner.clock)())
            .map(|_| ())
            .map_err(|reason| EgressError::Unavailable(reason.to_string()))
    }

    /// Register the owner's explicit approval of one inference endpoint.
    /// The caller must display and bind the model, input and purpose before invoking this.
    pub fn approve_inference(
        self: &Arc<Self>,
        destination: LogicalDestination,
        model: &str,
        requests: u64,
    ) -> Result<InferenceAccess, EgressError> {
        self.approve_inference_with_limit(destination, model, requests, INFERENCE_REQUEST_BYTES)
    }

    /// Register owner approval for reviewed inference with an explicit serialized
    /// JSON body limit for that review. The limit is finite and cannot exceed
    /// [`INFERENCE_MAX_REQUEST_BYTES`]; ordinary grants are unaffected.
    pub fn approve_inference_with_limit(
        self: &Arc<Self>,
        destination: LogicalDestination,
        model: &str,
        requests: u64,
        max_request_bytes: usize,
    ) -> Result<InferenceAccess, EgressError> {
        if max_request_bytes == 0 || max_request_bytes > INFERENCE_MAX_REQUEST_BYTES {
            return Err(EgressError::Unavailable(
                "inference request limit is outside the reviewed range".into(),
            ));
        }
        validate_inference_destination(&destination)?;
        let mut inner = lock(&self.inner);
        let handle = inner.next_handle();
        let grant = format!("inference-{handle}");
        let now = (inner.clock)();
        let zone = if destination.host().is_localhost() {
            Zone::Loopback
        } else {
            Zone::Public
        };
        let target_bytes = destination.request_target().len();
        let permission = EgressGrant::new(
            &grant,
            "owner approved scoped chat inference",
            &[WebOperation::Inference],
        )
        .origin_url(&destination.normalized())
        .zones(&[zone])
        .until(now.saturating_add(INFERENCE_GRANT_SECONDS))
        .requests(requests)
        .deadline(Duration::from_secs(INFERENCE_EXCHANGE_SECONDS))
        .total_bytes(INFERENCE_GRANT_BYTES)
        .request_bytes(max_request_bytes.saturating_add(target_bytes))
        .total_request_bytes(INFERENCE_GRANT_REQUEST_BYTES);
        permission
            .validate()
            .map_err(|error| EgressError::Unavailable(error.to_string()))?;
        let mut scope =
            CallerScope::new("chat:original-analysis").allowing(&[WebOperation::Inference]);
        scope.inference = Some((grant.clone(), destination.clone()));
        inner.sessions.insert(handle, scope);
        let session = CallerSession { handle };
        let request = EgressRequest::for_destination(WebOperation::Inference, destination.clone());
        if let Err(reason) = check_caller_policy(&inner, &session, &request, now) {
            let denied = inner.refuse(&session, &request, reason);
            inner.sessions.remove(&handle);
            return Err(EgressError::Denied(denied));
        }
        inner.grants.push(GrantState::new(permission));
        inner.record(
            "chat:original-analysis",
            WebOperation::Inference.name(),
            &destination.normalized(),
            "",
            Verdict::Approved,
            &grant,
        );
        Ok(InferenceAccess {
            broker: self.clone(),
            session,
            grant,
            destination,
            model: model.to_owned(),
            max_request_bytes,
        })
    }

    /// Withdraw the caller and request cancellation of its active exchanges.
    pub fn end_session(&self, session: &CallerSession) -> bool {
        let mut inner = lock(&self.inner);
        if inner.sessions.remove(&session.handle).is_none() {
            return false;
        }
        inner.cancel_active(|exchange| exchange.session == session.handle);
        true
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
            Some(index) => {
                inner.grants[index].replace(grant);
                inner.cancel_active(|exchange| exchange.grant_index == index);
            }
            None => inner.grants.push(GrantState::new(grant)),
        }
        Ok(())
    }

    /// Revoke a grant; it stays visible so the audit log can name it.
    pub fn revoke(&self, id: &str) -> bool {
        let mut inner = lock(&self.inner);
        let Some(index) = inner.grants.iter().position(|state| state.grant.id == id) else {
            return false;
        };
        inner.grants[index].revoke();
        inner.cancel_active(|exchange| exchange.grant_index == index);
        true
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
        let audit = lock(&self.inner).audit.clone();
        audit
            .map(|audit| {
                audit
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .read()
            })
            .unwrap_or_default()
    }

    /// Recheck the original caller, operation and grant for a cached result.
    /// This uses live policy and grant time without DNS or budget consumption.
    pub fn recheck_access(
        &self,
        session: &CallerSession,
        access: &EgressAccess,
    ) -> Result<(), EgressDenial> {
        let result =
            if *session == access.session && access.broker.ptr_eq(&Arc::downgrade(&self.inner)) {
                recheck_binding(
                    &lock(&self.inner),
                    session,
                    &access.request,
                    access.grant_index,
                    access.grant_revision,
                )
            } else {
                Err(DenialReason::UnknownCaller)
            };
        result.map_err(|reason| {
            denial(
                reason,
                access.request.operation.name(),
                access.request.destination.normalized(),
            )
        })
    }

    /// Recheck the admitted download caller and its local policy. With a network
    /// binding, also recheck the original grant before carrying out a short
    /// namespace operation under the same authorization lock.
    pub fn with_download_destination<T>(
        &self,
        session: &CallerSession,
        access: Option<&EgressAccess>,
        path: &std::path::Path,
        effect: DownloadEffect,
        apply: impl FnOnce() -> T,
    ) -> Result<T, EgressDenial> {
        let mut inner = lock(&self.inner);
        let scope = inner.sessions.get(&session.handle);
        let origin = scope
            .map_or("unknown", |scope| scope.origin.as_str())
            .to_string();
        let now = (inner.clock)();
        let check = || {
            let scope = scope.ok_or(DenialReason::UnknownCaller)?;
            if !scope.operations.contains(&WebOperation::Download) {
                return Err(DenialReason::CallerNotPermitted {
                    operation: WebOperation::Download,
                });
            }
            if let Some(access) = access {
                if access.session != *session
                    || access.request.operation != WebOperation::Download
                    || !access.broker.ptr_eq(&Arc::downgrade(&self.inner))
                {
                    return Err(DenialReason::UnknownCaller);
                }
                recheck_binding(
                    &inner,
                    session,
                    &access.request,
                    access.grant_index,
                    access.grant_revision,
                )?;
            }
            for operation in [Operation::Create, Operation::Write] {
                policy_grant(
                    &inner.policy,
                    &Request {
                        operation,
                        resource: Some(path.to_path_buf()),
                        destination: None,
                        origin: origin.clone(),
                    },
                    now,
                )?;
            }
            if effect == DownloadEffect::Replace {
                policy_grant(&inner.policy, &Request::delete(path, &origin), now)?;
            }
            Ok(())
        };
        let target = path.display().to_string();
        match check() {
            Ok(()) => {
                inner.record(
                    &origin,
                    "download.destination",
                    &target,
                    "",
                    Verdict::Allowed,
                    "local policy permitted the destination",
                );
                Ok(apply())
            }
            Err(reason) => {
                let denied = denial(reason, "download.destination", target);
                inner.record(
                    &origin,
                    denied.operation,
                    &denied.destination,
                    "",
                    Verdict::Denied,
                    denied.code(),
                );
                Err(denied)
            }
        }
    }

    /// Decide one request and reserve its budget against a single grant.
    ///
    /// Caller, policy and origin are checked before DNS, then rechecked before
    /// reserving against the live grant table. DNS never holds the table lock.
    pub fn authorize(
        &self,
        session: &CallerSession,
        request: EgressRequest,
    ) -> Result<AuthorizedEgress, EgressDenial> {
        self.authorize_controlled(session, request, &StreamControl::default())
    }

    /// Authorize an exchange while observing cancellation during DNS resolution.
    pub fn authorize_controlled(
        &self,
        session: &CallerSession,
        request: EgressRequest,
        control: &StreamControl,
    ) -> Result<AuthorizedEgress, EgressDenial> {
        let resolver = {
            let mut inner = lock(&self.inner);
            let now = (inner.clock)();
            check_caller_policy(&inner, session, &request, now)
                .and_then(|_| select_grants(&inner, session, &request, now))
                .and_then(|candidates| check_grant_budgets(&inner.grants, &candidates, &request))
                .map_err(|reason| inner.refuse(session, &request, reason))?;
            inner.resolver.clone()
        };
        let resolved =
            resolve_destination(resolver, &request.destination, request.timeout, control);

        let mut inner = lock(&self.inner);
        let now = (inner.clock)();
        let policy_grant = check_caller_policy(&inner, session, &request, now)
            .map_err(|reason| inner.refuse(session, &request, reason))?;
        let candidates = select_grants(&inner, session, &request, now)
            .map_err(|reason| inner.refuse(session, &request, reason))?;
        let resolved = resolved.map_err(|reason| inner.refuse(session, &request, reason))?;
        if control.is_cancelled() {
            return Err(inner.refuse(session, &request, DenialReason::Cancelled));
        }
        let (grant_index, budget) =
            reserve_grant(&mut inner.grants, candidates, &request, &resolved)
                .map_err(|reason| inner.refuse(session, &request, reason))?;

        let state = &inner.grants[grant_index];
        let grant_revision = state.revision;
        let grant = &state.grant;
        let origin = inner.sessions[&session.handle].origin.clone();
        let addresses: Vec<_> = resolved.iter().map(SocketAddr::ip).collect();
        let note = format!(
            "grant={} policy={policy_grant} zones={} timeout={}s response_bytes={} purpose={}",
            grant.id,
            grant
                .zones
                .iter()
                .map(|zone| zone.key())
                .collect::<Vec<_>>()
                .join("+"),
            budget.timeout.as_secs(),
            budget.response_bytes,
            request.purpose(),
        );
        inner.record(
            &origin,
            request.operation.name(),
            &request.destination.normalized(),
            &address_list(&addresses),
            Verdict::Allowed,
            &note,
        );

        Ok(AuthorizedEgress {
            inner: Arc::clone(&self.inner),
            session: session.clone(),
            request,
            grant_index,
            grant_revision,
            addresses,
            budget,
            origin,
            active: None,
            settled: false,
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

fn validate_inference_destination(destination: &LogicalDestination) -> Result<(), EgressError> {
    if destination.query().is_some()
        || (!destination.is_tls() && !destination.host().is_localhost())
    {
        return Err(EgressError::Unavailable(
            "inference requires HTTPS outside loopback and an endpoint without query parameters"
                .into(),
        ));
    }
    Ok(())
}

fn inference_policy_request(destination: &LogicalDestination) -> Request {
    Request {
        operation: Operation::Network,
        resource: Some(PathBuf::from(WebOperation::Inference.name())),
        destination: Some(Destination::Remote {
            host: destination.host().as_str(),
            path: destination.request_target(),
        }),
        origin: "chat:original-analysis".into(),
    }
}

fn inference_policy(
    policy: &Policy,
    mut request: Request,
    now: i64,
) -> Result<String, DenialReason> {
    request.operation = Operation::Network;
    // The scoped approval can answer a Network or Publish question. A denial still applies.
    let network = match policy_grant(policy, &request, now) {
        Ok(network) => network,
        Err(DenialReason::ApprovalRequired { .. }) => "scoped owner network approval".into(),
        Err(error) => return Err(error),
    };
    request.operation = Operation::Publish;
    match policy_grant(policy, &request, now) {
        Ok(publish) => Ok(format!("{network} + {publish}")),
        Err(DenialReason::ApprovalRequired { .. }) => {
            Ok(format!("{network} + scoped owner approval"))
        }
        Err(error) => Err(error),
    }
}

fn check_caller_policy(
    inner: &Inner,
    session: &CallerSession,
    request: &EgressRequest,
    now: i64,
) -> Result<String, DenialReason> {
    let scope = inner
        .sessions
        .get(&session.handle)
        .ok_or(DenialReason::UnknownCaller)?;
    if !scope.operations.contains(&request.operation) {
        return Err(DenialReason::CallerNotPermitted {
            operation: request.operation,
        });
    }
    if request.method == Method::JsonPost
        && !matches!(
            request.operation,
            WebOperation::Search | WebOperation::Mcp | WebOperation::Inference
        )
    {
        return Err(DenialReason::MethodDenied);
    }
    let mut policy_request = Request {
        operation: request.operation.policy_operation(),
        resource: Some(PathBuf::from(request.operation.name())),
        destination: Some(Destination::Remote {
            host: request.destination.host().as_str(),
            path: request.destination.request_target(),
        }),
        origin: scope.origin.clone(),
    };
    if request.operation == WebOperation::Inference {
        if !scope
            .inference
            .as_ref()
            .is_some_and(|(_, destination)| *destination == request.destination)
        {
            return Err(DenialReason::OriginDenied {
                origin: request.destination.origin(),
            });
        }
        return inference_policy(&inner.policy, policy_request, now);
    }
    let grant = policy_grant(&inner.policy, &policy_request, now)?;
    if request.operation == WebOperation::Mcp && !request.destination.host().is_localhost() {
        policy_request.operation = rc_core::policy::Operation::Publish;
        let publish = policy_grant(&inner.policy, &policy_request, now)?;
        return Ok(format!("{grant} + {publish}"));
    }
    Ok(grant)
}

fn policy_grant(policy: &Policy, request: &Request, now: i64) -> Result<String, DenialReason> {
    match policy.check(request, now) {
        Decision::Allow { grant } => Ok(grant),
        Decision::NeedsApproval { reason } => {
            Err(DenialReason::ApprovalRequired { message: reason })
        }
        Decision::Deny(denial) => Err(DenialReason::Policy {
            code: denial.reason.key().to_string(),
            message: denial.message,
        }),
    }
}

fn check_grant_revision(state: &GrantState, revision: u64, now: i64) -> Result<(), DenialReason> {
    let id = || state.grant.id.clone();
    if state.grant.revoked {
        Err(DenialReason::GrantRevoked { id: id() })
    } else if !state.grant.is_active(now) {
        Err(DenialReason::GrantExpired { id: id() })
    } else if state.revision != revision {
        Err(DenialReason::GrantChanged { id: id() })
    } else {
        Ok(())
    }
}

fn recheck_binding(
    inner: &Inner,
    session: &CallerSession,
    request: &EgressRequest,
    index: usize,
    revision: u64,
) -> Result<(), DenialReason> {
    let now = (inner.clock)();
    check_caller_policy(inner, session, request, now)?;
    check_grant_revision(&inner.grants[index], revision, now)
}

fn select_grants(
    inner: &Inner,
    session: &CallerSession,
    request: &EgressRequest,
    now: i64,
) -> Result<Vec<usize>, DenialReason> {
    let origin = request.destination.origin();
    let mut covered = Vec::new();
    let mut any_for_operation = false;
    let mut inactive = None;
    let bound = inner
        .sessions
        .get(&session.handle)
        .and_then(|scope| scope.inference.as_ref());
    for (index, state) in inner.grants.iter().enumerate() {
        if bound.is_some_and(|(id, _)| state.grant.id != *id) {
            continue;
        }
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
        return Ok(covered);
    }
    if let Some(reason) = inactive {
        return Err(reason);
    }
    if any_for_operation {
        Err(DenialReason::OriginDenied { origin })
    } else {
        Err(DenialReason::NoGrant)
    }
}

fn reserve_grant(
    grants: &mut [GrantState],
    candidates: Vec<usize>,
    request: &EgressRequest,
    addresses: &[SocketAddr],
) -> Result<(usize, Budget), DenialReason> {
    let mut outside_zones = None;
    let mut exhausted = None;
    for index in candidates {
        let state = &mut grants[index];
        if let Err(reason) = address::validate_addresses(addresses, &state.grant.zones) {
            outside_zones.get_or_insert(reason);
            continue;
        }
        let budget = grant_budget(&state.grant, request);
        match state.take_with_request(budget.response_bytes as u64, budget.request_bytes as u64) {
            Ok(()) => return Ok((index, budget)),
            Err(reason) => {
                exhausted.get_or_insert_with(|| DenialReason::GrantExhausted {
                    id: state.grant.id.clone(),
                    reason,
                });
            }
        }
    }
    Err(exhausted.unwrap_or_else(|| {
        DenialReason::ZoneDenied(outside_zones.expect("candidate grants were checked"))
    }))
}

fn grant_budget(grant: &EgressGrant, request: &EgressRequest) -> Budget {
    let timeout = grant
        .deadline
        .map_or(request.timeout, |limit| request.timeout.min(limit));
    let response_bytes = grant
        .max_response_bytes
        .map_or(request.response_bytes, |limit| {
            request.response_bytes.min(limit)
        });
    let request_bytes = grant
        .max_request_bytes
        .map_or(request.request_bytes, |limit| {
            request.request_bytes.min(limit)
        });
    Budget {
        timeout,
        connect_timeout: timeout.min(Duration::from_secs(8)),
        request_bytes,
        response_bytes: usize::try_from(response_bytes).unwrap_or(usize::MAX),
        phase_timeouts: request.phase_timeouts,
    }
}

fn check_grant_budgets(
    grants: &[GrantState],
    candidates: &[usize],
    request: &EgressRequest,
) -> Result<(), DenialReason> {
    let mut exhausted = None;
    for &index in candidates {
        let state = &grants[index];
        let budget = grant_budget(&state.grant, request);
        let bytes = budget.response_bytes as u64;
        match state
            .check_budget(bytes)
            .and_then(|()| state.check_request_budget(budget.request_bytes as u64))
        {
            Ok(()) => return Ok(()),
            Err(reason) => exhausted.get_or_insert_with(|| DenialReason::GrantExhausted {
                id: state.grant.id.clone(),
                reason,
            }),
        };
    }
    Err(exhausted.expect("candidate grants were checked"))
}

/// Resolve without holding the grant lock. Only the broker may authorize the answer.
fn resolve_destination(
    resolver: Arc<dyn Resolver>,
    destination: &LogicalDestination,
    timeout: Duration,
    control: &StreamControl,
) -> Result<Vec<SocketAddr>, DenialReason> {
    if control.is_cancelled() {
        return Err(DenialReason::Cancelled);
    }
    let port = destination.port();
    let addresses: Vec<SocketAddr> = match destination.host() {
        // A literal needs no resolver, so an address destination produces no DNS
        // traffic at all.
        Host::Address(address) => vec![SocketAddr::new(*address, port)],
        Host::Name(_) if destination.host().is_localhost() => vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ],
        Host::Name(name) => {
            let lookup = resolver
                .start(name.clone(), port)
                .map_err(resolution_denial)?;
            let deadline = Instant::now() + timeout.min(Duration::from_secs(7200));
            lookup
                .wait(deadline, &|| control.is_cancelled())
                .map_err(resolution_denial)?
        }
    };
    Ok(addresses)
}

fn resolution_denial(error: ResolveError) -> DenialReason {
    match error {
        ResolveError::Cancelled => DenialReason::Cancelled,
        error => DenialReason::ResolutionFailed {
            code: error.code(),
            message: error.to_string(),
        },
    }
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
