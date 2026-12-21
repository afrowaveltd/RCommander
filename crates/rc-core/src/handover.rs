//! Headless CHAT.3 / CHAT.3a handover policy (first slice).
//!
//! When a turn cannot continue on its current route, this module decides whether one other
//! already-authorized route may continue automatically, or whether the request waits with a
//! reason. It is pure policy: it calls no provider, starts nothing, writes nothing and never
//! widens a grant. A prior authorization belongs to one endpoint, account and route; it does not
//! travel to another destination. Explicit model-only choices and pinned scored attempts never
//! switch. Every destination is rechecked for authorization, policy, capability, context,
//! availability, budget and price knowledge before anything would be sent.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RouteKey {
    pub connection_id: String,
    pub model: String,
}

impl RouteKey {
    pub fn new(connection_id: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            connection_id: connection_id.into(),
            model: model.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Organization {
    Afrowave,
    External,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DestinationPolicy {
    #[default]
    AnyAuthorized,
    AfrowaveOnly,
    LocalOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationAuthorization {
    pub route: RouteKey,
    pub endpoint: String,
    pub account: String,
    pub granted: bool,
    pub revoked: bool,
}

impl DestinationAuthorization {
    /// True when this grant authorizes exactly this route, endpoint and account.
    pub fn active_for(&self, route: &RouteKey, endpoint: &str, account: &str) -> bool {
        self.granted
            && !self.revoked
            && &self.route == route
            && self.endpoint == endpoint
            && self.account == account
    }

    pub fn grant(route: RouteKey, endpoint: impl Into<String>, account: impl Into<String>) -> Self {
        Self {
            route,
            endpoint: endpoint.into(),
            account: account.into(),
            granted: true,
            revoked: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Selection {
    /// The route order decides; a compatible authorized route may continue automatically.
    #[default]
    Automatic,
    /// Prefer this route, but an authorized alternative may continue automatically.
    Prefer(RouteKey),
    /// Only this route. No other route may answer.
    Only(RouteKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteCost {
    Free,
    Known(u64),
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    /// Spending limit for this turn/account bucket; `None` means no automatic cap is known.
    pub limit: Option<u64>,
    pub spent: u64,
}

impl Budget {
    pub fn remaining(self) -> Option<u64> {
        self.limit.map(|limit| limit.saturating_sub(self.spent))
    }
}

/// Provider failure categories that need different recovery strategies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFailure {
    /// The model stopped at its output length limit: continue or shorten, not switch needlessly.
    OutputLength,
    /// The request exceeds the model context window: shrink or choose a larger-context route.
    ContextWindow,
    /// A transient request-rate limit: wait/retry later or use another authorized route.
    RateLimit,
    /// The account/provider quota is exhausted: another provider/account or wait for reset.
    QuotaExhausted,
    /// Credit is insufficient: do not blindly retry; another authorized route or owner action.
    InsufficientCredit,
    /// The model is unavailable or retired: another route; do not loop on the same model.
    ModelUnavailable,
    /// A transient transport/network failure: another authorized route or safe retry.
    Transport,
    #[default]
    Other,
}

impl ProviderFailure {
    pub fn classify_message(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
        if has(&[
            "insufficient credit",
            "insufficient credits",
            "out of credits",
            "not enough credit",
            "payment required",
            "billing",
            "http 402",
            "402 payment",
        ]) {
            return Self::InsufficientCredit;
        }
        if has(&[
            "context length",
            "context window",
            "maximum context",
            "max context",
            "too many tokens",
            "context_length_exceeded",
            "prompt is too long",
            "exceeds the context",
            "exceed context",
            "input is too long",
        ]) {
            return Self::ContextWindow;
        }
        if has(&[
            "rate limit",
            "rate_limit",
            "too many requests",
            "http 429",
            "429 too many",
            "requests per minute",
            "tokens per minute",
        ]) {
            return Self::RateLimit;
        }
        if has(&[
            "quota",
            "usage limit",
            "monthly limit",
            "limit exceeded for this account",
        ]) {
            return Self::QuotaExhausted;
        }
        if has(&[
            "model not found",
            "no such model",
            "does not exist",
            "model is unavailable",
            "model unavailable",
            "is retired",
            "has been retired",
            "deprecated model",
            "http 404",
            "http 410",
            "server answered 404",
            "server answered 410",
            "not available",
        ]) {
            return Self::ModelUnavailable;
        }
        if has(&[
            "max_output_tokens",
            "max output tokens",
            "output token limit",
            "output limit",
            "length limit",
            "finish_reason: length",
            "finish_reason=length",
            "done_reason: length",
            "cut off by the generation limit",
            "stopped because of length",
            "max_tokens",
        ]) {
            return Self::OutputLength;
        }
        if has(&[
            "request failed",
            "connection",
            "timed out",
            "timeout",
            "transport",
            "stream disconnected",
            "worker disconnected",
            "could not be reached",
            "network error",
            "unexpected eof",
        ]) {
            return Self::Transport;
        }
        Self::Other
    }

    /// Whether moving to another authorized route is a sensible recovery for this failure.
    /// Output length is handled by continuation; Other stays the owner's failure.
    pub fn allows_route_handover(self) -> bool {
        !matches!(self, Self::OutputLength | Self::Other)
    }

    pub fn strategy_key(self) -> &'static str {
        match self {
            Self::OutputLength => "provider.strategy.output_length",
            Self::ContextWindow => "provider.strategy.context_window",
            Self::RateLimit => "provider.strategy.rate_limit",
            Self::QuotaExhausted => "provider.strategy.quota",
            Self::InsufficientCredit => "provider.strategy.credit",
            Self::ModelUnavailable => "provider.strategy.unavailable",
            Self::Transport => "provider.strategy.transport",
            Self::Other => "provider.strategy.other",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteOutcome {
    /// This turn performed no write or side-effect operation.
    #[default]
    NoWrite,
    /// A write completed and its result is confirmed.
    Confirmed,
    /// The outcome of a write is unknown; verify it before handing the turn over.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateRoute {
    pub key: RouteKey,
    pub provider: String,
    pub local: bool,
    pub organization: Organization,
    pub endpoint: String,
    pub account: String,
    /// A grant issued for this exact destination, endpoint and account.
    pub authorization: Option<DestinationAuthorization>,
    pub available: bool,
    /// `None` means the destination window is unknown; it is never unlimited.
    pub context_tokens: Option<u64>,
    pub tools: Vec<String>,
    pub supports_reasoning: bool,
    pub languages: Vec<String>,
    pub cost: RouteCost,
}

impl CandidateRoute {
    pub fn new(
        key: RouteKey,
        provider: impl Into<String>,
        local: bool,
        organization: Organization,
    ) -> Self {
        Self {
            key,
            provider: provider.into(),
            local,
            organization,
            endpoint: "http://127.0.0.1:11434".into(),
            account: "local".into(),
            authorization: None,
            available: true,
            context_tokens: Some(65_536),
            tools: Vec::new(),
            supports_reasoning: false,
            // Empty means no verified language restriction; callers only reject an
            // explicitly known mismatch instead of inventing a fixed language list.
            languages: Vec::new(),
            cost: if local {
                RouteCost::Free
            } else {
                RouteCost::Unknown
            },
        }
    }

    pub fn authorized(mut self, endpoint: &str, account: &str) -> Self {
        self.endpoint = endpoint.into();
        self.account = account.into();
        self.authorization = Some(DestinationAuthorization {
            route: self.key.clone(),
            endpoint: endpoint.into(),
            account: account.into(),
            granted: true,
            revoked: false,
        });
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnRequirements {
    pub participant: String,
    pub turn_id: u64,
    pub required_tools: Vec<String>,
    pub context_tokens: u64,
    pub reasoning: bool,
    pub language: String,
    pub policy: DestinationPolicy,
    pub selection: Selection,
}

impl TurnRequirements {
    pub fn new(participant: impl Into<String>, turn_id: u64) -> Self {
        Self {
            participant: participant.into(),
            turn_id,
            required_tools: Vec::new(),
            context_tokens: 8_192,
            reasoning: false,
            language: "en".into(),
            policy: DestinationPolicy::AnyAuthorized,
            selection: Selection::Automatic,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    ExplicitOnly,
    Pinned,
    Draining,
    Policy,
    Unauthorized,
    Revoked,
    Unavailable,
    MissingTool,
    ContextTooSmall,
    ContextUnknown,
    ReasoningUnsupported,
    LanguageUnsupported,
    UnknownPrice,
    BudgetExceeded,
    VerifyWrite,
    NoCandidates,
}

impl WaitReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::ExplicitOnly => "handover.wait.explicit_only",
            Self::Pinned => "handover.wait.pinned",
            Self::Draining => "handover.wait.draining",
            Self::Policy => "handover.wait.policy",
            Self::Unauthorized => "handover.wait.unauthorized",
            Self::Revoked => "handover.wait.revoked",
            Self::Unavailable => "handover.wait.unavailable",
            Self::MissingTool => "handover.wait.missing_tool",
            Self::ContextTooSmall => "handover.wait.context",
            Self::ContextUnknown => "handover.wait.context_unknown",
            Self::ReasoningUnsupported => "handover.wait.reasoning",
            Self::LanguageUnsupported => "handover.wait.language",
            Self::UnknownPrice => "handover.wait.unknown_price",
            Self::BudgetExceeded => "handover.wait.budget",
            Self::VerifyWrite => "handover.wait.unknown_write",
            Self::NoCandidates => "handover.wait.none",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoverRequest {
    pub requirements: TurnRequirements,
    /// The route whose attempt cannot continue. It is never selected again in this turn.
    pub failed: RouteKey,
    /// True only after the old attempt was reconciled/drained at the verified boundary.
    pub old_attempt_drained: bool,
    /// The verified outcome of any write/side effect from the old attempt.
    pub write_outcome: WriteOutcome,
    /// Every route already attempted for this turn; no route may loop back into this list.
    pub tried: Vec<RouteKey>,
    /// A scored attempt (Phase 45) stays pinned to its original configuration.
    pub pinned: bool,
    pub budget: Budget,
    pub candidates: Vec<CandidateRoute>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoverOutcome {
    Continue {
        route: RouteKey,
        provider: String,
        model: String,
        local: bool,
        participant: String,
        turn_id: u64,
        effective_reasoning: bool,
    },
    Wait {
        reason: WaitReason,
        /// Why each candidate in route order was rejected, for a transparent waiting view.
        rejected: Vec<(RouteKey, WaitReason)>,
        keep_pending: bool,
    },
}

fn reject(reason: WaitReason) -> WaitReason {
    reason
}

/// Choose the first compatible, authorized route in the owner's order, or keep the request waiting.
pub fn handover(request: &HandoverRequest) -> HandoverOutcome {
    let wait = |reason: WaitReason, rejected: Vec<(RouteKey, WaitReason)>| HandoverOutcome::Wait {
        reason,
        rejected,
        keep_pending: true,
    };
    if matches!(&request.requirements.selection, Selection::Only(_)) {
        return wait(WaitReason::ExplicitOnly, Vec::new());
    }
    if request.pinned {
        return wait(WaitReason::Pinned, Vec::new());
    }
    if !request.old_attempt_drained {
        return wait(WaitReason::Draining, Vec::new());
    }
    if request.write_outcome == WriteOutcome::Unknown {
        return wait(WaitReason::VerifyWrite, Vec::new());
    }
    if request.candidates.is_empty() {
        return wait(WaitReason::NoCandidates, Vec::new());
    }
    let mut rejected = Vec::new();
    for candidate in &request.candidates {
        let reason = candidate_rejection(request, candidate);
        match reason {
            None => {
                return HandoverOutcome::Continue {
                    route: candidate.key.clone(),
                    provider: candidate.provider.clone(),
                    model: candidate.key.model.clone(),
                    local: candidate.local,
                    participant: request.requirements.participant.clone(),
                    turn_id: request.requirements.turn_id,
                    effective_reasoning: request.requirements.reasoning
                        && candidate.supports_reasoning,
                };
            }
            Some(reason) => rejected.push((candidate.key.clone(), reason)),
        }
    }

    let meaningful = rejected
        .iter()
        .find(|(key, _)| *key != request.failed && !request.tried.contains(key))
        .or_else(|| rejected.first());
    wait(
        meaningful
            .map(|(_, reason)| reject(*reason))
            .unwrap_or(WaitReason::NoCandidates),
        rejected,
    )
}

fn candidate_rejection(
    request: &HandoverRequest,
    candidate: &CandidateRoute,
) -> Option<WaitReason> {
    if candidate.key == request.failed || request.tried.contains(&candidate.key) {
        return Some(WaitReason::Unavailable);
    }
    if !candidate.available {
        return Some(WaitReason::Unavailable);
    }
    match &candidate.authorization {
        None => return Some(WaitReason::Unauthorized),
        Some(auth) => {
            if auth.revoked {
                return Some(WaitReason::Revoked);
            }
            if !auth.granted
                || auth.route != candidate.key
                || auth.endpoint != candidate.endpoint
                || auth.account != candidate.account
            {
                return Some(WaitReason::Unauthorized);
            }
        }
    }
    let requirements = &request.requirements;
    match requirements.policy {
        DestinationPolicy::AfrowaveOnly if candidate.organization != Organization::Afrowave => {
            return Some(WaitReason::Policy);
        }
        DestinationPolicy::LocalOnly if !candidate.local => return Some(WaitReason::Policy),
        _ => {}
    }
    let available_tools: BTreeSet<&str> = candidate.tools.iter().map(String::as_str).collect();
    if requirements
        .required_tools
        .iter()
        .any(|tool| !available_tools.contains(tool.as_str()))
    {
        return Some(WaitReason::MissingTool);
    }
    match candidate.context_tokens {
        Some(tokens) if tokens >= requirements.context_tokens => {}
        Some(_) => return Some(WaitReason::ContextTooSmall),
        None => return Some(WaitReason::ContextUnknown),
    }
    if requirements.reasoning && !candidate.supports_reasoning {
        return Some(WaitReason::ReasoningUnsupported);
    }
    if !candidate.languages.is_empty()
        && !candidate
            .languages
            .iter()
            .any(|language| language == &requirements.language)
    {
        return Some(WaitReason::LanguageUnsupported);
    }
    match candidate.cost {
        RouteCost::Free => {}
        RouteCost::Unknown if !candidate.local => return Some(WaitReason::UnknownPrice),
        RouteCost::Known(cost) => match request.budget.remaining() {
            Some(remaining) if cost <= remaining => {}
            None if request.budget.limit.is_none() => {}
            _ => return Some(WaitReason::BudgetExceeded),
        },
        RouteCost::Unknown => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(connection: &str, model: &str, local: bool) -> CandidateRoute {
        CandidateRoute::new(
            RouteKey::new(connection, model),
            if local { "ollama" } else { "deepseek" },
            local,
            if local {
                Organization::Afrowave
            } else {
                Organization::External
            },
        )
        .authorized("https://api.example.test", "account-1")
    }

    fn request(failed: RouteKey, candidates: Vec<CandidateRoute>) -> HandoverRequest {
        HandoverRequest {
            requirements: TurnRequirements::new("participant-a", 7),
            failed,
            old_attempt_drained: true,
            write_outcome: WriteOutcome::NoWrite,
            tried: Vec::new(),
            pinned: false,
            budget: Budget {
                limit: Some(1_000),
                spent: 0,
            },
            candidates,
        }
    }

    #[test]
    fn picks_the_first_compatible_authorized_route_in_order() {
        let failed = RouteKey::new("c-local", "m-old");
        let good = route("c-local", "m-next", true);
        let later = route("c-cloud", "m-later", false);
        let outcome = handover(&request(failed, vec![good.clone(), later]));
        let HandoverOutcome::Continue {
            route,
            provider,
            model,
            local,
            participant,
            turn_id,
            ..
        } = outcome
        else {
            panic!("expected a continuation: {outcome:?}");
        };
        assert_eq!(route, good.key);
        assert_eq!(provider, "ollama");
        assert_eq!(model, "m-next");
        assert!(local);
        assert_eq!(participant, "participant-a");
        assert_eq!(turn_id, 7);
    }

    #[test]
    fn an_explicit_model_only_choice_never_switches() {
        let failed = RouteKey::new("c-local", "m-old");
        let mut req = request(failed, vec![route("c-local", "m-next", true)]);
        req.requirements.selection = Selection::Only(RouteKey::new("c-local", "m-old"));
        assert!(matches!(
            handover(&req),
            HandoverOutcome::Wait {
                reason: WaitReason::ExplicitOnly,
                keep_pending: true,
                ..
            }
        ));
    }

    #[test]
    fn a_prior_grant_for_another_endpoint_or_account_does_not_travel() {
        let failed = RouteKey::new("c-local", "m-old");
        let mut candidate = route("c-cloud", "m-next", false);
        candidate.authorization = Some(DestinationAuthorization {
            route: candidate.key.clone(),
            endpoint: "https://other.example.test".into(),
            account: "account-1".into(),
            granted: true,
            revoked: false,
        });
        assert!(matches!(
            handover(&request(failed.clone(), vec![candidate])),
            HandoverOutcome::Wait {
                reason: WaitReason::Unauthorized,
                ..
            }
        ));
        let mut revoked = route("c-cloud", "m-next", false);
        revoked.authorization.as_mut().unwrap().revoked = true;
        assert!(matches!(
            handover(&request(failed, vec![revoked])),
            HandoverOutcome::Wait {
                reason: WaitReason::Revoked,
                ..
            }
        ));
    }

    type Mutation = fn(&mut HandoverRequest, &mut CandidateRoute);

    #[test]
    fn missing_capability_context_reasoning_or_language_rejects_the_candidate() {
        let failed = RouteKey::new("c-local", "m-old");
        let cases: [(WaitReason, Mutation); 4] = [
            (
                WaitReason::MissingTool,
                |req: &mut HandoverRequest, c: &mut CandidateRoute| {
                    req.requirements.required_tools.push("web".into());
                    c.tools.clear();
                },
            ),
            (
                WaitReason::ContextTooSmall,
                |req: &mut HandoverRequest, c: &mut CandidateRoute| {
                    req.requirements.context_tokens = 200_000;
                    c.context_tokens = Some(65_536);
                },
            ),
            (
                WaitReason::ReasoningUnsupported,
                |req: &mut HandoverRequest, c: &mut CandidateRoute| {
                    req.requirements.reasoning = true;
                    c.supports_reasoning = false;
                },
            ),
            (
                WaitReason::LanguageUnsupported,
                |req: &mut HandoverRequest, c: &mut CandidateRoute| {
                    req.requirements.language = "cs".into();
                    c.languages = vec!["en".into()];
                },
            ),
        ];
        for (expected, mutate) in cases {
            let mut req = request(failed.clone(), vec![route("c-local", "m-next", true)]);
            let mut candidate = route("c-local", "m-next", true);
            mutate(&mut req, &mut candidate);
            req.candidates = vec![candidate];
            let outcome = handover(&req);
            let HandoverOutcome::Wait {
                reason,
                rejected,
                keep_pending,
            } = outcome
            else {
                panic!("expected wait for {expected:?}, got {outcome:?}");
            };
            assert_eq!(reason, expected);
            assert_eq!(rejected[0].1, expected);
            assert!(keep_pending);
        }
    }

    #[test]
    fn destination_policy_can_keep_a_route_afrowave_or_local() {
        let failed = RouteKey::new("c-local", "m-old");
        let remote = route("c-cloud", "m-next", false);
        let mut req = request(failed.clone(), vec![remote]);
        req.requirements.policy = DestinationPolicy::AfrowaveOnly;
        assert!(matches!(
            handover(&req),
            HandoverOutcome::Wait {
                reason: WaitReason::Policy,
                ..
            }
        ));
        req.requirements.policy = DestinationPolicy::LocalOnly;
        assert!(matches!(
            handover(&req),
            HandoverOutcome::Wait {
                reason: WaitReason::Policy,
                ..
            }
        ));
    }

    #[test]
    fn unknown_price_and_exhausted_budget_keep_the_request_waiting() {
        let failed = RouteKey::new("c-local", "m-old");
        let mut remote = route("c-cloud", "m-paid", false);
        remote.cost = RouteCost::Unknown;
        let req = request(failed.clone(), vec![remote]);
        assert!(matches!(
            handover(&req),
            HandoverOutcome::Wait {
                reason: WaitReason::UnknownPrice,
                ..
            }
        ));
        let mut paid = route("c-cloud", "m-paid", false);
        paid.cost = RouteCost::Known(150);
        let mut req = request(failed, vec![paid]);
        req.budget = Budget {
            limit: Some(100),
            spent: 0,
        };
        assert!(matches!(
            handover(&req),
            HandoverOutcome::Wait {
                reason: WaitReason::BudgetExceeded,
                ..
            }
        ));
    }

    #[test]
    fn an_undrained_old_attempt_or_tried_route_never_loops() {
        let failed = RouteKey::new("c-local", "m-old");
        let next = route("c-local", "m-next", true);
        let mut req = request(failed.clone(), vec![next.clone()]);
        req.old_attempt_drained = false;
        assert!(matches!(
            handover(&req),
            HandoverOutcome::Wait {
                reason: WaitReason::Draining,
                ..
            }
        ));
        let mut req = request(failed.clone(), vec![next]);
        req.tried = vec![RouteKey::new("c-local", "m-next")];
        assert!(matches!(handover(&req), HandoverOutcome::Wait { .. }));
        let mut req = request(failed.clone(), vec![route("c-local", "m-failed", true)]);
        req.failed = RouteKey::new("c-local", "m-failed");
        assert!(matches!(handover(&req), HandoverOutcome::Wait { .. }));
    }

    #[test]
    fn pinned_scored_attempts_and_unavailable_routes_wait_safely() {
        let failed = RouteKey::new("c-local", "m-old");
        let mut req = request(failed.clone(), vec![route("c-local", "m-next", true)]);
        req.pinned = true;
        assert!(matches!(
            handover(&req),
            HandoverOutcome::Wait {
                reason: WaitReason::Pinned,
                ..
            }
        ));
        let mut unavailable = route("c-local", "m-next", true);
        unavailable.available = false;
        let req = request(failed, vec![unavailable]);
        let HandoverOutcome::Wait {
            reason, rejected, ..
        } = handover(&req)
        else {
            panic!("expected wait");
        };
        assert_eq!(reason, WaitReason::Unavailable);
        assert_eq!(rejected.len(), 1);
    }

    #[test]
    fn a_grant_only_authorizes_its_exact_route_endpoint_and_account() {
        let key = RouteKey::new("c-cloud", "m-paid");
        let grant =
            DestinationAuthorization::grant(key.clone(), "https://api.example.test", "account-1");
        assert!(grant.active_for(&key, "https://api.example.test", "account-1"));
        assert!(!grant.active_for(&key, "https://other.example.test", "account-1"));
        assert!(!grant.active_for(&key, "https://api.example.test", "account-2"));
        let other = RouteKey::new("c-cloud", "m-other");
        assert!(!grant.active_for(&other, "https://api.example.test", "account-1"));
        let mut revoked = grant.clone();
        revoked.revoked = true;
        assert!(!revoked.active_for(&key, "https://api.example.test", "account-1"));
    }

    #[test]
    fn a_known_price_without_a_budget_cap_is_not_invented_as_over_budget() {
        let failed = RouteKey::new("c-local", "m-old");
        let mut paid = route("c-cloud", "m-paid", false);
        paid.cost = RouteCost::Known(150);
        let mut req = request(failed, vec![paid]);
        req.budget = Budget {
            limit: None,
            spent: 0,
        };
        assert!(matches!(handover(&req), HandoverOutcome::Continue { .. }));
    }

    #[test]
    fn an_unknown_write_outcome_is_verified_before_any_handover() {
        let failed = RouteKey::new("c-local", "m-old");
        let mut req = request(failed.clone(), vec![route("c-local", "m-next", true)]);
        req.write_outcome = WriteOutcome::Unknown;
        let outcome = handover(&req);
        assert!(matches!(
            outcome,
            HandoverOutcome::Wait {
                reason: WaitReason::VerifyWrite,
                keep_pending: true,
                ..
            }
        ));
        req.write_outcome = WriteOutcome::Confirmed;
        assert!(matches!(handover(&req), HandoverOutcome::Continue { .. }));
        req.write_outcome = WriteOutcome::NoWrite;
        assert!(matches!(handover(&req), HandoverOutcome::Continue { .. }));
    }

    #[test]
    fn an_empty_candidate_list_keeps_the_pending_request() {
        let failed = RouteKey::new("c-local", "m-old");
        assert!(matches!(
            handover(&request(failed, Vec::new())),
            HandoverOutcome::Wait {
                reason: WaitReason::NoCandidates,
                keep_pending: true,
                ..
            }
        ));
    }

    #[test]
    fn provider_failures_are_classified_for_distinct_recovery_strategies() {
        use ProviderFailure::*;
        assert_eq!(
            ProviderFailure::classify_message("context length exceeded: 131072 tokens"),
            ContextWindow
        );
        assert_eq!(
            ProviderFailure::classify_message(
                "The request failed: server answered 410 for /api/chat"
            ),
            ModelUnavailable
        );
        assert_eq!(
            ProviderFailure::classify_message("HTTP 429 Too Many Requests: rate limit"),
            RateLimit
        );
        assert_eq!(
            ProviderFailure::classify_message("You exceeded your current quota"),
            QuotaExhausted
        );
        assert_eq!(
            ProviderFailure::classify_message("Insufficient credit; payment required"),
            InsufficientCredit
        );
        assert_eq!(
            ProviderFailure::classify_message("max_output_tokens stopped at the output limit"),
            OutputLength
        );
        assert_eq!(
            ProviderFailure::classify_message("stream disconnected: connection reset"),
            Transport
        );
        assert_eq!(
            ProviderFailure::classify_message("model not found: retired alias"),
            ModelUnavailable
        );
        assert!(!OutputLength.allows_route_handover());
        assert!(ContextWindow.allows_route_handover());
        assert!(RateLimit.allows_route_handover());
        assert!(QuotaExhausted.allows_route_handover());
        assert!(InsufficientCredit.allows_route_handover());
        assert!(ModelUnavailable.allows_route_handover());
        assert!(Transport.allows_route_handover());
        assert!(!Other.allows_route_handover());
        assert_eq!(
            OutputLength.strategy_key(),
            "provider.strategy.output_length"
        );
    }
}
