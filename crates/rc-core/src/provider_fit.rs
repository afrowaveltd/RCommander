//! What a candidate model can and cannot be relied on for.
//!
//! This is **not** a router. It is an evaluation the existing router, the workload executor
//! and the interface can each ask before choosing a model: given the facts the catalogue and
//! the ledger actually hold, does this candidate meet a requirement, refuse it, or leave the
//! answer unknown?
//!
//! The distinction between "refused" and "unknown" is the whole point. A price that was never
//! configured, a quota with no balance, a context capacity the provider never reported and an
//! availability nobody probed are all *unknown*, and unknown must never be presented as
//! acceptable or as unacceptable. Nothing here invents telemetry.
//!
//! Facts come from types that already exist — [`ModelProfile`], [`ResolvedModel`] and the
//! quota ledger — rather than from a parallel model registry.

use crate::knowledge::Privacy;
use crate::model_catalog::{Capability, ModelCatalog, ModelProfile};

/// The requirements a step places on the model that will run it.
#[derive(Clone, Debug, Default)]
pub struct Requirement {
    /// The most sensitive material the step will contain.
    pub privacy: Privacy,
    /// An interface feature the step needs, when it needs one.
    pub capability: Option<Capability>,
    /// Tokens the step must fit, when that is estimated at all.
    pub tokens: Option<u64>,
    /// The most the owner will pay for this step, in the catalogue's relative price class.
    pub max_price_class: Option<u8>,
}

impl Requirement {
    /// A requirement with only a privacy level.
    pub fn local_only() -> Self {
        Self {
            privacy: Privacy::Private,
            ..Self::default()
        }
    }

    /// Require an interface feature.
    pub fn needing(mut self, capability: Capability) -> Self {
        self.capability = Some(capability);
        self
    }

    /// Require room for this many tokens.
    pub fn fitting(mut self, tokens: u64) -> Self {
        self.tokens = Some(tokens);
        self
    }

    /// Refuse a candidate priced above this class.
    pub fn costing_at_most(mut self, price_class: u8) -> Self {
        self.max_price_class = Some(price_class);
        self
    }
}

/// What is known about one candidate, field by field.
///
/// Every `Option` is honest: `None` means "not known", never "zero" and never "fine".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CandidateFacts {
    /// Catalogue id.
    pub model_id: String,
    pub connection_id: String,
    /// The owner's locality classification, never inferred from a price or a name.
    pub local: bool,
    pub enabled: bool,
    pub capabilities: Vec<Capability>,
    /// The effective context limit for this configured model, when it is known.
    pub context_tokens: Option<u64>,
    /// Owner-defined relative price class, 0..=5.
    pub price_class: Option<u8>,
    /// Remaining tokens on the tightest applicable quota, when it is known.
    pub quota_remaining: Option<u64>,
    /// Whether the provider last answered, when anything probed it.
    pub reachable: Option<bool>,
}

impl CandidateFacts {
    /// Read the facts the catalogue actually holds for one model.
    ///
    /// `local` is *derived* from the catalogue's evidence, not read from the legacy flag: a caller
    /// comparing candidates must rank them by where inference really runs.
    pub fn from_profile(catalog: &ModelCatalog, profile: &ModelProfile) -> Self {
        Self {
            model_id: profile.id.clone(),
            connection_id: profile.connection_id.clone(),
            local: crate::providers::model_locality(catalog, profile)
                .locality
                .is_on_device(),
            enabled: profile.enabled,
            capabilities: profile.effective_capabilities().into_iter().collect(),
            context_tokens: profile.effective_context_tokens(),
            price_class: profile.price_class,
            // The ledger is a separate fact, filled by the caller that has one.
            quota_remaining: None,
            reachable: None,
        }
    }

    /// Attach what the ledger knows about the remaining allowance.
    pub fn with_quota(mut self, remaining: Option<u64>) -> Self {
        self.quota_remaining = remaining;
        self
    }

    /// Attach what a probe observed about reachability.
    pub fn with_reachability(mut self, reachable: Option<bool>) -> Self {
        self.reachable = reachable;
        self
    }
}

/// Why a candidate cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The owner switched the model or its connection off.
    Disabled,
    /// The step needs an interface feature this model does not have.
    MissingCapability(Capability),
    /// The step contains material this model must not see.
    Privacy,
    /// The provider was probed and did not answer.
    Unreachable,
    /// A known remaining allowance is smaller than the step needs.
    QuotaShort,
    /// A known capacity is smaller than the step needs.
    ContextTooSmall,
    /// A known price class is above what the owner allowed.
    TooExpensive,
}

impl Refusal {
    /// The stable name used in reports and message keys.
    pub fn name(self) -> &'static str {
        match self {
            Refusal::Disabled => "provider_fit.disabled",
            Refusal::MissingCapability(_) => "provider_fit.missing_capability",
            Refusal::Privacy => "provider_fit.privacy",
            Refusal::Unreachable => "provider_fit.unreachable",
            Refusal::QuotaShort => "provider_fit.quota_short",
            Refusal::ContextTooSmall => "provider_fit.context_too_small",
            Refusal::TooExpensive => "provider_fit.too_expensive",
        }
    }
}

/// A fact that would have decided the question but is not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unknown {
    /// Context capacity was never configured or reported.
    Context,
    /// The remaining allowance is not known.
    Quota,
    /// The price class was never classified.
    Price,
    /// Nothing has probed the provider.
    Reachability,
}

impl Unknown {
    /// The stable name used in reports and message keys.
    pub fn name(self) -> &'static str {
        match self {
            Unknown::Context => "provider_fit.unknown_context",
            Unknown::Quota => "provider_fit.unknown_quota",
            Unknown::Price => "provider_fit.unknown_price",
            Unknown::Reachability => "provider_fit.unknown_reachability",
        }
    }
}

/// The verdict for one candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fit {
    /// Usable, with every fact that mattered known.
    Suitable,
    /// Usable, but at least one relevant fact is unknown.
    ///
    /// This is deliberately distinct from [`Fit::Suitable`]: a caller may accept an unknown
    /// (the ledger has no balance yet), but it must do so knowingly.
    SuitableWithUnknown(Vec<Unknown>),
    /// Not usable, with the reason.
    Refused(Refusal),
}

impl Fit {
    /// True when this candidate may be used at all.
    pub fn usable(&self) -> bool {
        !matches!(self, Fit::Refused(_))
    }

    /// True when every relevant fact was known.
    pub fn certain(&self) -> bool {
        matches!(self, Fit::Suitable)
    }

    /// The unknowns, when there are any.
    pub fn unknowns(&self) -> &[Unknown] {
        match self {
            Fit::SuitableWithUnknown(unknowns) => unknowns,
            _ => &[],
        }
    }
}

/// Evaluate one candidate against one requirement.
///
/// Refusals are decided first and only from known facts. Anything the requirement needs and
/// the facts do not provide is reported as unknown rather than assumed either way.
pub fn evaluate(facts: &CandidateFacts, requirement: &Requirement) -> Fit {
    if !facts.enabled {
        return Fit::Refused(Refusal::Disabled);
    }
    // Privacy is never negotiable and is decided from the owner's own locality classification.
    if requirement.privacy == Privacy::Private && !facts.local {
        return Fit::Refused(Refusal::Privacy);
    }
    if let Some(capability) = requirement.capability
        && !facts.capabilities.contains(&capability)
    {
        // A missing capability is a known "no", not an unknown.
        return Fit::Refused(Refusal::MissingCapability(capability));
    }
    if facts.reachable == Some(false) {
        return Fit::Refused(Refusal::Unreachable);
    }
    if let Some(needed) = requirement.tokens {
        if let Some(capacity) = facts.context_tokens
            && capacity < needed
        {
            return Fit::Refused(Refusal::ContextTooSmall);
        }
        if let Some(remaining) = facts.quota_remaining
            && remaining < needed
        {
            return Fit::Refused(Refusal::QuotaShort);
        }
    }
    if let (Some(limit), Some(price)) = (requirement.max_price_class, facts.price_class)
        && price > limit
    {
        return Fit::Refused(Refusal::TooExpensive);
    }

    let mut unknowns = Vec::new();
    if requirement.tokens.is_some() {
        if facts.context_tokens.is_none() {
            unknowns.push(Unknown::Context);
        }
        if facts.quota_remaining.is_none() {
            unknowns.push(Unknown::Quota);
        }
    }
    if requirement.max_price_class.is_some() && facts.price_class.is_none() {
        unknowns.push(Unknown::Price);
    }
    if facts.reachable.is_none() {
        unknowns.push(Unknown::Reachability);
    }
    if unknowns.is_empty() {
        Fit::Suitable
    } else {
        Fit::SuitableWithUnknown(unknowns)
    }
}

/// One evaluated candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evaluated {
    pub candidate: CandidateFacts,
    pub fit: Fit,
}

/// Evaluate many candidates and order the usable ones.
///
/// The order is deterministic and states the owner's priorities: a local candidate first when
/// privacy permits, then the cheapest *known* price, then the largest *known* capacity, then
/// the catalogue id so the result never depends on iteration order. A candidate whose price or
/// capacity is unknown sorts after one whose is known, because a guess is not a preference.
pub fn evaluate_all(candidates: &[CandidateFacts], requirement: &Requirement) -> Vec<Evaluated> {
    let mut evaluated: Vec<Evaluated> = candidates
        .iter()
        .map(|candidate| Evaluated {
            candidate: candidate.clone(),
            fit: evaluate(candidate, requirement),
        })
        .collect();
    evaluated.sort_by(|left, right| {
        let key = |item: &Evaluated| {
            (
                // Usable first.
                u8::from(!item.fit.usable()),
                // Local first: it discloses least.
                u8::from(!item.candidate.local),
                // Known price before unknown, then cheapest.
                item.candidate.price_class.is_none(),
                item.candidate.price_class.unwrap_or(u8::MAX),
                // Known capacity before unknown, then largest.
                item.candidate.context_tokens.is_none(),
                std::cmp::Reverse(item.candidate.context_tokens.unwrap_or(0)),
                item.candidate.model_id.clone(),
            )
        };
        key(left).cmp(&key(right))
    });
    evaluated
}

/// The usable candidates, in preference order.
pub fn preferred(evaluated: &[Evaluated]) -> impl Iterator<Item = &Evaluated> {
    evaluated.iter().filter(|item| item.fit.usable())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(id: &str) -> CandidateFacts {
        CandidateFacts {
            model_id: id.into(),
            connection_id: "default".into(),
            local: true,
            enabled: true,
            capabilities: vec![Capability::Text],
            context_tokens: Some(32_000),
            price_class: Some(1),
            quota_remaining: Some(100_000),
            reachable: Some(true),
        }
    }

    fn open() -> Requirement {
        Requirement {
            privacy: Privacy::Public,
            ..Requirement::default()
        }
    }

    #[test]
    fn a_candidate_with_every_known_fact_suits_the_request() {
        let fit = evaluate(&facts("a"), &open().fitting(1_000).costing_at_most(2));
        assert_eq!(fit, Fit::Suitable);
        assert!(fit.certain());
        assert!(fit.usable());
        assert!(fit.unknowns().is_empty());
    }

    #[test]
    fn a_disabled_candidate_is_refused_rather_than_unknown() {
        let mut disabled = facts("a");
        disabled.enabled = false;
        assert_eq!(
            evaluate(&disabled, &open()),
            Fit::Refused(Refusal::Disabled)
        );
    }

    #[test]
    fn private_material_never_goes_to_a_remote_candidate() {
        let mut remote = facts("a");
        remote.local = false;
        assert_eq!(
            evaluate(&remote, &Requirement::local_only()),
            Fit::Refused(Refusal::Privacy)
        );
        // A public request may use it.
        assert!(evaluate(&remote, &open()).usable());
    }

    #[test]
    fn a_missing_capability_is_a_known_refusal_and_an_unknown_capacity_is_not() {
        let mut limited = facts("a");
        limited.capabilities = vec![Capability::Text];
        assert_eq!(
            evaluate(&limited, &open().needing(Capability::ToolCalling)),
            Fit::Refused(Refusal::MissingCapability(Capability::ToolCalling))
        );
        let mut unreported = facts("b");
        unreported.context_tokens = None;
        assert_eq!(
            evaluate(&unreported, &open().fitting(1_000)),
            Fit::SuitableWithUnknown(vec![Unknown::Context]),
            "an unreported capacity is unknown, not a failure and not a pass"
        );
    }

    #[test]
    fn known_shortfalls_refuse_and_unknown_balances_do_not() {
        let mut tight = facts("a");
        tight.quota_remaining = Some(10);
        assert_eq!(
            evaluate(&tight, &open().fitting(1_000)),
            Fit::Refused(Refusal::QuotaShort)
        );
        let mut unknown_quota = facts("b");
        unknown_quota.quota_remaining = None;
        let fit = evaluate(&unknown_quota, &open().fitting(1_000));
        assert_eq!(fit, Fit::SuitableWithUnknown(vec![Unknown::Quota]));
        assert!(fit.usable(), "an unknown balance is not a refusal");
    }

    #[test]
    fn a_small_capacity_is_a_refusal_when_it_is_known() {
        let mut small = facts("a");
        small.context_tokens = Some(500);
        assert_eq!(
            evaluate(&small, &open().fitting(1_000)),
            Fit::Refused(Refusal::ContextTooSmall)
        );
    }

    #[test]
    fn price_is_compared_only_when_both_sides_are_known() {
        let mut pricey = facts("a");
        pricey.price_class = Some(5);
        assert_eq!(
            evaluate(&pricey, &open().costing_at_most(2)),
            Fit::Refused(Refusal::TooExpensive)
        );
        let mut unclassified = facts("b");
        unclassified.price_class = None;
        assert_eq!(
            evaluate(&unclassified, &open().costing_at_most(2)),
            Fit::SuitableWithUnknown(vec![Unknown::Price])
        );
        // With no budget stated, the price class is irrelevant and not reported.
        let fit = evaluate(&pricey, &open());
        assert_eq!(fit, Fit::Suitable);
    }

    #[test]
    fn an_unreachable_provider_is_refused_and_an_unprobed_one_is_unknown() {
        let mut down = facts("a");
        down.reachable = Some(false);
        assert_eq!(evaluate(&down, &open()), Fit::Refused(Refusal::Unreachable));
        let mut unprobed = facts("b");
        unprobed.reachable = None;
        assert_eq!(
            evaluate(&unprobed, &open()),
            Fit::SuitableWithUnknown(vec![Unknown::Reachability])
        );
    }

    #[test]
    fn the_order_prefers_local_then_cheapest_then_largest_and_is_deterministic() {
        let mut remote = facts("remote");
        remote.local = false;
        remote.price_class = Some(0);
        remote.context_tokens = Some(256_000);
        let mut local_small = facts("local-small");
        local_small.price_class = Some(2);
        local_small.context_tokens = Some(8_000);
        let mut local_cheap = facts("local-cheap");
        local_cheap.price_class = Some(1);
        local_cheap.context_tokens = Some(16_000);
        let mut unknown_price = facts("unknown-price");
        unknown_price.price_class = None;
        let candidates = [remote, local_small, local_cheap, unknown_price];
        let first = evaluate_all(&candidates, &open());
        let order: Vec<&str> = preferred(&first)
            .map(|item| item.candidate.model_id.as_str())
            .collect();
        assert_eq!(
            order,
            ["local-cheap", "local-small", "unknown-price", "remote"],
            "local first, then known price, then unknown price"
        );
        // Same input, same order.
        let again = evaluate_all(&candidates, &open());
        let again_order: Vec<&str> = preferred(&again)
            .map(|item| item.candidate.model_id.as_str())
            .collect();
        assert_eq!(order, again_order);
        // And the expensive remote is still usable for a public request.
        assert!(first.iter().all(|item| item.fit.usable()));
    }

    #[test]
    fn an_unusable_candidate_sorts_last_and_is_not_offered() {
        let mut disabled = facts("disabled");
        disabled.enabled = false;
        let candidates = [disabled, facts("usable")];
        let evaluated = evaluate_all(&candidates, &open());
        assert_eq!(evaluated[0].candidate.model_id, "usable");
        let offered: Vec<&str> = preferred(&evaluated)
            .map(|item| item.candidate.model_id.as_str())
            .collect();
        assert_eq!(offered, ["usable"]);
    }

    #[test]
    fn every_refusal_and_unknown_has_a_stable_name() {
        for refusal in [
            Refusal::Disabled,
            Refusal::MissingCapability(Capability::Text),
            Refusal::Privacy,
            Refusal::Unreachable,
            Refusal::QuotaShort,
            Refusal::ContextTooSmall,
            Refusal::TooExpensive,
        ] {
            assert!(refusal.name().starts_with("provider_fit."), "{refusal:?}");
        }
        for unknown in [
            Unknown::Context,
            Unknown::Quota,
            Unknown::Price,
            Unknown::Reachability,
        ] {
            assert!(unknown.name().starts_with("provider_fit."), "{unknown:?}");
        }
    }

    /// One profile in the smallest catalogue that makes its locality derivable.
    fn catalog_for(profile: &ModelProfile) -> crate::model_catalog::ModelCatalog {
        crate::model_catalog::ModelCatalog {
            connections: vec![crate::providers::ProviderConnection::new(
                profile.connection_id.clone(),
                "http://127.0.0.1:11434",
            )],
            models: vec![profile.clone()],
            ..crate::model_catalog::ModelCatalog::default()
        }
    }

    #[test]
    fn facts_from_a_profile_carry_only_what_the_catalogue_holds() {
        let profile = ModelProfile {
            id: "tiny".into(),
            connection_id: "default".into(),
            model_id: "tiny:1b".into(),
            equivalence_group: None,
            enabled: true,
            local: true,
            price_class: None,
            context_tokens: None,
            max_output_tokens: None,
            capabilities: [Capability::Text].into_iter().collect(),
            specialties: Default::default(),
            quota_ids: Vec::new(),
            observed: None,
            ..ModelProfile::default()
        };
        let facts = CandidateFacts::from_profile(&catalog_for(&profile), &profile);
        assert_eq!(facts.model_id, "tiny");
        assert_eq!(facts.context_tokens, None, "the catalogue knew nothing");
        assert_eq!(facts.quota_remaining, None, "the ledger is a separate fact");
        assert_eq!(facts.reachable, None, "nobody probed it");
        // And the evaluation says so rather than guessing.
        let fit = evaluate(&facts, &open().fitting(1_000));
        assert_eq!(
            fit.unknowns(),
            [Unknown::Context, Unknown::Quota, Unknown::Reachability]
        );
    }
}
