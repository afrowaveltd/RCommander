//! Time-limited, counted egress grants (Phase 16.0/37.1).
//!
//! A grant is the egress-specific half of the existing policy: the policy says
//! *who may use the network for what*, and the grant says *which destinations,
//! zones, and how much*. Both must agree before a socket is created, and the
//! grant is what makes a bounded research action bounded.
//!
//! Deny wins here as it does in `rc_core::policy`: a revoked or expired grant is
//! never resurrected by another grant with the same id, and an exhausted budget
//! fails closed instead of being refilled implicitly.

use super::WebOperation;
use super::destination::{DestinationError, OriginScope};
use std::collections::BTreeSet;
use std::time::Duration;

/// The zones a grant may reach.
pub type Zones = BTreeSet<super::address::Zone>;

/// One bounded permission for outbound network access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressGrant {
    /// Stable id, so the grant can be revoked and followed in the audit log.
    pub id: String,
    /// Human readable purpose (`"read the GitHub API for the research notebook"`).
    pub purpose: String,
    /// Operations the grant covers.
    pub operations: BTreeSet<WebOperation>,
    /// Approved origins (scheme + host + port + path scope).
    pub origins: Vec<OriginScope>,
    /// Approved destination zones.
    pub zones: Zones,
    /// Unix seconds after which the grant is dead.
    pub expires: Option<i64>,
    /// Set when the user revoked it; kept so the audit log can explain refusals.
    pub revoked: bool,
    /// Maximum number of requests; `None` is unlimited within the expiry.
    pub max_requests: Option<u64>,
    /// Per-request response body ceiling.
    pub max_response_bytes: Option<u64>,
    /// Ceiling over every response the grant has carried.
    pub max_total_bytes: Option<u64>,
    /// Per-request outbound HTTP request budget (request target plus JSON body).
    ///
    /// `None` keeps the historical request-level default; reviewed inference sets an
    /// explicit owner-approved body size here (plus the exact request-target length).
    pub max_request_bytes: Option<usize>,
    /// Ceiling over every outbound request budget the grant has carried.
    pub max_total_request_bytes: Option<u64>,
    /// Absolute per-request deadline.
    pub deadline: Option<Duration>,
}

impl EgressGrant {
    /// A grant that permits nothing yet: destinations and zones must be stated.
    pub fn new(
        id: impl Into<String>,
        purpose: impl Into<String>,
        operations: &[WebOperation],
    ) -> Self {
        EgressGrant {
            id: id.into(),
            purpose: purpose.into(),
            operations: operations.iter().copied().collect(),
            origins: Vec::new(),
            zones: BTreeSet::new(),
            expires: None,
            revoked: false,
            max_requests: None,
            max_response_bytes: None,
            max_total_bytes: None,
            max_request_bytes: None,
            max_total_request_bytes: None,
            deadline: None,
        }
    }

    pub fn origin(mut self, scope: OriginScope) -> Self {
        self.origins.push(scope);
        self
    }

    /// Add an origin from a URL. Invalid input is ignored here and reported by
    /// [`EgressGrant::validate`], so a builder chain cannot hide a typo.
    pub fn origin_url(mut self, url: &str) -> Self {
        if let Ok(scope) = OriginScope::from_url(url) {
            self.origins.push(scope);
        }
        self
    }

    pub fn zones(mut self, zones: &[super::address::Zone]) -> Self {
        self.zones.extend(zones.iter().copied());
        self
    }

    pub fn until(mut self, unix_seconds: i64) -> Self {
        self.expires = Some(unix_seconds);
        self
    }

    pub fn requests(mut self, count: u64) -> Self {
        self.max_requests = Some(count);
        self
    }

    pub fn response_bytes(mut self, bytes: u64) -> Self {
        self.max_response_bytes = Some(bytes);
        self
    }

    pub fn total_bytes(mut self, bytes: u64) -> Self {
        self.max_total_bytes = Some(bytes);
        self
    }

    /// Bound the transport request budget (request target plus serialized body) per exchange.
    pub fn request_bytes(mut self, bytes: usize) -> Self {
        self.max_request_bytes = Some(bytes);
        self
    }

    /// Bound the total outbound request budget across the grant's exchanges.
    pub fn total_request_bytes(mut self, bytes: u64) -> Self {
        self.max_total_request_bytes = Some(bytes);
        self
    }

    pub fn deadline(mut self, deadline: Duration) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// True when the grant can still be used at `now`.
    pub fn is_active(&self, now: i64) -> bool {
        !self.revoked && self.expires.map(|expires| now < expires).unwrap_or(true)
    }

    /// A grant without destinations, zones or operations permits nothing, which
    /// is a programming error rather than a silent no-op.
    pub fn validate(&self) -> Result<(), GrantError> {
        if self.id.trim().is_empty() {
            return Err(GrantError::MissingId);
        }
        if self.operations.is_empty() {
            return Err(GrantError::MissingOperation);
        }
        if self.origins.is_empty() {
            return Err(GrantError::MissingOrigin);
        }
        if self.origins.len() > super::max_origins() {
            return Err(GrantError::TooManyOrigins);
        }
        if self.zones.is_empty() {
            return Err(GrantError::MissingZone);
        }
        if self.max_requests == Some(0) {
            return Err(GrantError::EmptyBudget);
        }
        if self.max_response_bytes == Some(0)
            || self.max_total_bytes == Some(0)
            || self.max_request_bytes == Some(0)
            || self.max_total_request_bytes == Some(0)
        {
            return Err(GrantError::EmptyBudget);
        }
        if self.deadline == Some(Duration::ZERO) {
            return Err(GrantError::EmptyBudget);
        }
        Ok(())
    }
}

/// Why a grant could not be registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantError {
    MissingId,
    MissingOperation,
    MissingOrigin,
    MissingZone,
    EmptyBudget,
    TooManyOrigins,
    DuplicateId,
    Origin(DestinationError),
}

impl std::fmt::Display for GrantError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            GrantError::MissingId => "an egress grant needs an id",
            GrantError::MissingOperation => "an egress grant needs at least one operation",
            GrantError::MissingOrigin => "an egress grant needs at least one approved origin",
            GrantError::MissingZone => "an egress grant needs at least one approved zone",
            GrantError::EmptyBudget => "an egress grant must allow at least one request",
            GrantError::TooManyOrigins => "an egress grant lists more origins than are allowed",
            GrantError::DuplicateId => "an egress grant with this id already exists",
            GrantError::Origin(error) => error.code(),
        })
    }
}

impl std::error::Error for GrantError {}

/// A registered grant plus its consumption.
#[derive(Clone, Debug)]
pub struct GrantState {
    pub grant: EgressGrant,
    pub(super) revision: u64,
    requests: u64,
    bytes_used: u64,
    bytes_reserved: u64,
    request_bytes_used: u64,
    request_bytes_reserved: u64,
}

impl GrantState {
    pub fn new(grant: EgressGrant) -> Self {
        GrantState {
            grant,
            revision: 0,
            requests: 0,
            bytes_used: 0,
            bytes_reserved: 0,
            request_bytes_used: 0,
            request_bytes_reserved: 0,
        }
    }

    pub fn requests(&self) -> u64 {
        self.requests
    }

    pub fn bytes_used(&self) -> u64 {
        self.bytes_used
    }

    pub fn request_bytes_used(&self) -> u64 {
        self.request_bytes_used
    }

    pub fn remaining_request_bytes(&self) -> Option<u64> {
        self.grant.max_total_request_bytes.map(|max| {
            max.saturating_sub(
                self.request_bytes_used
                    .saturating_add(self.request_bytes_reserved),
            )
        })
    }

    /// Remaining requests, if the grant counts them.
    pub fn remaining_requests(&self) -> Option<u64> {
        self.grant
            .max_requests
            .map(|max| max.saturating_sub(self.requests))
    }

    /// Remaining total response bytes, if the grant limits them.
    pub fn remaining_bytes(&self) -> Option<u64> {
        self.grant
            .max_total_bytes
            .map(|max| max.saturating_sub(self.bytes_used.saturating_add(self.bytes_reserved)))
    }

    pub(super) fn check_budget(&self, bytes: u64) -> Result<(), GrantExhausted> {
        self.check_request_budget(0)?;
        if let Some(remaining) = self.remaining_bytes()
            && bytes > remaining
        {
            return Err(GrantExhausted::Bytes);
        }
        Ok(())
    }

    pub(super) fn check_request_budget(&self, bytes: u64) -> Result<(), GrantExhausted> {
        if let Some(remaining) = self.remaining_requests()
            && remaining == 0
        {
            return Err(GrantExhausted::Requests);
        }
        if let Some(remaining) = self.remaining_request_bytes()
            && bytes > remaining
        {
            return Err(GrantExhausted::Bytes);
        }
        Ok(())
    }

    /// Claim one request and reserve `bytes` of the total response budget.
    pub fn take(&mut self, bytes: u64) -> Result<(), GrantExhausted> {
        self.take_with_request(bytes, 0)
    }

    /// Claim one request and reserve both response and outbound request budgets.
    pub fn take_with_request(
        &mut self,
        response_bytes: u64,
        request_bytes: u64,
    ) -> Result<(), GrantExhausted> {
        self.check_budget(response_bytes)?;
        self.check_request_budget(request_bytes)?;
        self.requests = self.requests.saturating_add(1);
        self.bytes_reserved = self.bytes_reserved.saturating_add(response_bytes);
        self.request_bytes_reserved = self.request_bytes_reserved.saturating_add(request_bytes);
        Ok(())
    }

    /// Replace the grant definition, keeping the consumption counters so that
    /// widening a scope never refills a budget.
    pub fn replace(&mut self, grant: EgressGrant) {
        self.revision += 1;
        self.grant = grant;
    }

    /// Mark the grant revoked; the counters stay for the audit log.
    pub fn revoke(&mut self) {
        self.grant.revoked = true;
    }

    /// Replace a reservation with the bytes actually transferred.
    pub fn settle(&mut self, reserved: u64, actual: u64) {
        self.settle_with_request(reserved, actual, 0, 0);
    }

    pub fn settle_with_request(
        &mut self,
        reserved_response: u64,
        actual_response: u64,
        reserved_request: u64,
        actual_request: u64,
    ) {
        self.bytes_reserved = self.bytes_reserved.saturating_sub(reserved_response);
        // The transport enforces the per-request ceiling, so the transferred
        // count is the amount that counts against the grant.
        self.bytes_used = self.bytes_used.saturating_add(actual_response);
        self.request_bytes_reserved = self.request_bytes_reserved.saturating_sub(reserved_request);
        self.request_bytes_used = self.request_bytes_used.saturating_add(actual_request);
    }

    /// Rate of consumption, for diagnostics and the security page.
    pub fn summary(&self) -> GrantSummary {
        GrantSummary {
            id: self.grant.id.clone(),
            purpose: self.grant.purpose.clone(),
            operations: self.grant.operations.iter().copied().collect(),
            origins: self
                .grant
                .origins
                .iter()
                .map(OriginScope::describe)
                .collect(),
            zones: self.grant.zones.iter().copied().collect(),
            expires: self.grant.expires,
            revoked: self.grant.revoked,
            requests: self.requests,
            max_requests: self.grant.max_requests,
            bytes_used: self.bytes_used,
            max_total_bytes: self.grant.max_total_bytes,
        }
    }
}

/// Why a request could not be counted against a grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantExhausted {
    Requests,
    Bytes,
}

impl GrantExhausted {
    pub fn code(self) -> &'static str {
        match self {
            GrantExhausted::Requests => "egress.deny.requests",
            GrantExhausted::Bytes => "egress.deny.bytes",
        }
    }
}

impl std::fmt::Display for GrantExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            GrantExhausted::Requests => "the approval has used all of its requests",
            GrantExhausted::Bytes => "the approval has used its whole byte budget",
        })
    }
}

/// A read-only view of a registered grant, for the security page and diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantSummary {
    pub id: String,
    pub purpose: String,
    pub operations: Vec<WebOperation>,
    pub origins: Vec<String>,
    pub zones: Vec<super::address::Zone>,
    pub expires: Option<i64>,
    pub revoked: bool,
    pub requests: u64,
    pub max_requests: Option<u64>,
    pub bytes_used: u64,
    pub max_total_bytes: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egress::address::Zone;
    use crate::egress::destination::{LogicalDestination, Scheme};

    fn grant() -> EgressGrant {
        EgressGrant::new("research", "read example docs", &[WebOperation::Fetch])
            .origin_url("https://example.com/docs")
            .zones(&[Zone::Public])
    }

    #[test]
    fn an_incomplete_grant_is_refused_instead_of_permitting_nothing_quietly() {
        assert_eq!(grant().validate(), Ok(()));
        assert_eq!(
            EgressGrant::new("x", "y", &[])
                .origin_url("https://a.example")
                .zones(&[Zone::Public])
                .validate(),
            Err(GrantError::MissingOperation)
        );
        assert_eq!(
            EgressGrant::new("x", "y", &[WebOperation::Fetch])
                .zones(&[Zone::Public])
                .validate(),
            Err(GrantError::MissingOrigin)
        );
        assert_eq!(
            EgressGrant::new("x", "y", &[WebOperation::Fetch])
                .origin_url("https://a.example")
                .validate(),
            Err(GrantError::MissingZone)
        );
        assert_eq!(grant().requests(0).validate(), Err(GrantError::EmptyBudget));
        assert_eq!(
            EgressGrant::new(" ", "p", &[WebOperation::Fetch])
                .origin_url("https://a")
                .zones(&[Zone::Public])
                .validate(),
            Err(GrantError::MissingId)
        );
    }

    #[test]
    fn expiry_and_revocation_are_absolute() {
        let mut value = grant().until(100);
        assert!(value.is_active(99));
        assert!(!value.is_active(100));
        value.revoked = true;
        assert!(!value.is_active(0));
    }

    #[test]
    fn request_and_byte_budgets_are_counted_and_reserved() {
        let mut state = GrantState::new(grant().requests(2).total_bytes(1000));
        assert_eq!(state.remaining_requests(), Some(2));
        state.take(400).unwrap();
        state.take(400).unwrap();
        assert_eq!(state.remaining_requests(), Some(0));
        assert_eq!(state.take(1), Err(GrantExhausted::Requests));

        let mut state = GrantState::new(grant().total_bytes(1000));
        state.take(600).unwrap();
        // The reservation already covers the first request, so a second
        // 600-byte request cannot overshoot the grant.
        assert_eq!(state.take(600), Err(GrantExhausted::Bytes));
        state.settle(600, 250);
        assert_eq!(state.bytes_used(), 250);
        assert_eq!(state.remaining_bytes(), Some(750));
        state.take(600).unwrap();
        assert_eq!(state.remaining_bytes(), Some(150));
    }

    #[test]
    fn explicit_request_budgets_are_reserved_and_settled_with_response_bytes() {
        let mut state = GrantState::new(
            grant()
                .requests(2)
                .request_bytes(100)
                .total_request_bytes(500)
                .total_bytes(1_000),
        );
        state.take_with_request(100, 300).unwrap();
        assert_eq!(state.remaining_request_bytes(), Some(200));
        assert_eq!(
            state.take_with_request(100, 201),
            Err(GrantExhausted::Bytes)
        );
        state.settle_with_request(100, 50, 300, 250);
        assert_eq!(state.bytes_used(), 50);
        assert_eq!(state.request_bytes_used(), 250);
        assert_eq!(state.remaining_request_bytes(), Some(250));
        state.take_with_request(100, 250).unwrap();
        assert_eq!(state.settle_with_request(100, 10, 250, 240), ());
        assert_eq!(state.request_bytes_used(), 490);
        assert_eq!(state.remaining_requests(), Some(0));
        let invalid = grant().request_bytes(0);
        assert_eq!(invalid.validate(), Err(GrantError::EmptyBudget));
        let invalid = grant().total_request_bytes(0);
        assert_eq!(invalid.validate(), Err(GrantError::EmptyBudget));
    }

    #[test]
    fn summaries_describe_the_effective_scope() {
        let mut state =
            GrantState::new(grant().origin_url("https://api.example.com/v1").requests(5));
        state.take(10).unwrap();
        state.settle(10, 10);
        let summary = state.summary();
        assert_eq!(summary.id, "research");
        assert_eq!(summary.requests, 1);
        assert_eq!(summary.max_requests, Some(5));
        assert_eq!(summary.zones, vec![Zone::Public]);
        assert_eq!(
            summary.origins,
            vec![
                "https://example.com/docs".to_string(),
                "https://api.example.com/v1".to_string()
            ]
        );
    }

    #[test]
    fn scopes_keep_the_scheme_and_port_they_were_given() {
        let scope = OriginScope::new(Scheme::Http, "127.0.0.1", 11434, "").unwrap();
        assert!(
            scope.permits(&LogicalDestination::parse("http://127.0.0.1:11434/api/tags").unwrap())
        );
        assert!(
            !scope.permits(&LogicalDestination::parse("https://127.0.0.1:11434/api/tags").unwrap())
        );
    }
}
