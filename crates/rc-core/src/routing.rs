//! The deterministic router (Phase 16.20, fourth slice).
//!
//! [`admission::admit`](crate::admission::admit) answers "may *this* model run *this* request".
//! The router answers the question before it: **which** model should, given the owner's ordered
//! preferences, the catalogue's capabilities, the egress decision and the budget.
//!
//! Three rules decide everything, and all three are the owner's:
//!
//! 1. **The route order is the ranking.** A candidate appears because the owner listed it for this
//!    workload. Unless the owner opts into cost-aware ordering, the first eligible one wins.
//!    Opt-in routes consider manual priority, locality and known prices among the same candidates.
//! 2. **Eligibility is admission's job.** Every candidate goes through the same checks a single
//!    model gets — enabled, capability, egress, context, waits, known allowance — so a routed
//!    request and a direct one cannot disagree about what is allowed.
//! 3. **Refusal is explained, never silent.** Each skipped candidate carries its own reason, and
//!    an exhausted route reports the earliest recovery it can honestly name plus the action the
//!    owner chose (`ask`, `wait`, `fallback`).
//!
//! Two of the catalogue's fallback fields have a meaning here and are honoured:
//! `prefer_equivalent` moves a user-verified equivalent binding to the front of the remaining
//! candidates once the primary is unavailable, and `on_exhausted` decides what happens when
//! nothing is eligible. `return_to_primary` and `fallback_token_budget` are recorded but not yet
//! enforced: they need per-route accounting (how much of the fallback ceiling this task has spent)
//! that the ledger does not keep yet, and the router does not guess at a budget.
//!
//! The router is pure: same catalogue, ledger, task and instant give the same answer, which is
//! what lets the wizard, the status line and the tests agree about a decision.

use crate::admission::{self, Admission, Grant, Refusal, Requirement};
use crate::model_catalog::{ExhaustedAction, ModelCatalog, ModelProfile, RoutingPreference};
use crate::provider_fit::{self, CandidateFacts, Fit};
use crate::quota::{QuotaLedger, Remaining};
use std::collections::BTreeSet;

/// What a workload asks for, before a model has been chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workload {
    /// Route key the owner's preferences are written under (`chat`, `coding`, `default`, …).
    pub task: String,
    pub prompt_tokens: u64,
    pub max_output_tokens: u64,
    pub requires: BTreeSet<crate::model_catalog::Capability>,
    /// Whether this request's data may reach a provider the device does not host.
    pub allow_remote: bool,
}

impl Workload {
    /// A plain text workload for `task`.
    pub fn text(task: impl Into<String>, prompt_tokens: u64, max_output_tokens: u64) -> Self {
        Workload {
            task: task.into(),
            prompt_tokens,
            max_output_tokens,
            requires: [crate::model_catalog::Capability::Text]
                .into_iter()
                .collect(),
            allow_remote: false,
        }
    }

    /// The tokens a chosen model must be able to reserve.
    pub fn reservation_tokens(&self) -> u64 {
        self.prompt_tokens.saturating_add(self.max_output_tokens)
    }
}

/// One candidate the router looked at and did not choose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub model_id: String,
    pub reason: Refusal,
}

/// Why this model and not another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceReason {
    /// Position in the owner's ordered list (0 is the preferred model).
    pub preference: usize,
    /// Owner's price class, shown as evidence; it did not reorder anything.
    pub price_class: Option<u8>,
    /// True when the connection is on this machine.
    pub local: bool,
    pub fit: Fit,
    /// Quote for the full input at uncached rates and the reserved output.
    pub estimated_cost_microusd: Option<u64>,
    pub remaining_credit_microusd: Option<u64>,
    /// Set when the choice came from `prefer_equivalent`: the group that was honoured, and the
    /// model whose exhaustion caused the search.
    pub equivalent: Option<(String, String)>,
}

/// What the router decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// This model may run the request; the grant is what admission returned.
    Chosen {
        model_id: String,
        grant: Grant,
        reason: Box<ChoiceReason>,
        /// Candidates examined before this one, with their reasons.
        skipped: Vec<Skipped>,
    },
    /// Nothing in the route is eligible right now.
    ///
    /// `until` is the earliest recovery the router can honestly name (a provider wait or a known
    /// window rollover); `None` means the recovery is unknown, which the caller must not read as
    /// "soon".
    Unavailable {
        task: String,
        action: ExhaustedAction,
        until: Option<i64>,
        skipped: Vec<Skipped>,
    },
    /// The catalogue has no route for this workload, so nothing may be sent implicitly.
    NoRoute {
        task: String,
        /// The route key that was consulted after the exact match failed, when there was one.
        fallback_task: Option<String>,
    },
}

impl Decision {
    /// The chosen model, when there is one.
    pub fn model_id(&self) -> Option<&str> {
        match self {
            Decision::Chosen { model_id, .. } => Some(model_id),
            _ => None,
        }
    }

    /// Every candidate the router looked at, in the order it looked.
    pub fn skipped(&self) -> &[Skipped] {
        match self {
            Decision::Chosen { skipped, .. } | Decision::Unavailable { skipped, .. } => skipped,
            Decision::NoRoute { .. } => &[],
        }
    }
}

/// Effective chat preferences. Preserve the owner's order, but ensure an enabled,
/// resolvable local text model can serve chat when no such model was listed.
/// Never add a remote model, enable a disabled model, or alter saved settings.
pub fn chat_catalogue(catalog: &ModelCatalog) -> ModelCatalog {
    chat_catalogue_with_fallback(catalog, None)
}

pub(crate) fn chat_catalogue_with_fallback(
    catalog: &ModelCatalog,
    preferred: Option<&str>,
) -> ModelCatalog {
    let mut effective = catalog.clone();
    let usable_local = |model: &ModelProfile| is_local_chat_candidate(catalog, model);
    let mut route = route_for(catalog, "chat").cloned().unwrap_or_default();
    if route.model_ids.iter().any(|id| {
        catalog
            .models
            .iter()
            .any(|model| model.id == *id && usable_local(model))
    }) {
        return effective;
    }
    let candidates = || catalog.models.iter().filter(|model| usable_local(model));
    let Some(local) = preferred
        .and_then(|id| candidates().find(|model| model.id == id))
        .or_else(|| candidates().next())
    else {
        return effective;
    };
    route.task = "chat".into();
    route.model_ids.push(local.id.clone());
    if let Some(existing) = effective
        .routes
        .iter_mut()
        .find(|route| route.task == "chat")
    {
        *existing = route;
    } else {
        effective.routes.push(route);
    }
    effective
}

/// Whether a catalogue model has an enabled on-device text binding.
///
/// "Local" here means established on-device inference, which is derived from evidence rather than read
/// from the owner's old checkbox: see [`crate::locality`].
pub fn is_local_chat_candidate(catalog: &ModelCatalog, model: &ModelProfile) -> bool {
    crate::providers::model_locality(catalog, model)
        .locality
        .is_on_device()
        && model.enabled
        && model
            .effective_capabilities()
            .contains(&crate::model_catalog::Capability::Text)
        && crate::providers::resolve(catalog, &model.id).is_ok()
}

/// Choose the model for `workload` at `now`.
///
/// This is a decision, not a reservation: nothing is held and nothing is dialed. A caller that
/// acts on it must still reserve the grant and persist the intent (see `rc-runtime`).
pub fn choose(
    catalog: &ModelCatalog,
    ledger: &QuotaLedger,
    workload: &Workload,
    now: i64,
) -> Decision {
    let Some(route) = route_for(catalog, &workload.task) else {
        return Decision::NoRoute {
            task: workload.task.clone(),
            fallback_task: None,
        };
    };
    let order = ordered(catalog, ledger, workload, now, route);
    let estimate = |model: &ModelProfile| {
        let request = candidate_requirement(model, workload);
        model
            .prices_at(now)
            .estimate(request.prompt_tokens, 0, request.max_output_tokens)
    };
    let mut skipped = Vec::new();
    let mut recoveries: Vec<i64> = Vec::new();
    for candidate in &order {
        let entry = candidate.model;
        match candidate_admission(catalog, ledger, entry, workload, now) {
            Admission::Admitted(grant) => {
                let quota = entry
                    .quota_ids
                    .iter()
                    .filter_map(|id| match ledger.remaining(id, now) {
                        Remaining::Known { tokens, .. } => Some(tokens),
                        Remaining::Unknown(_) => None,
                    })
                    .min();
                let facts = CandidateFacts::from_profile(catalog, entry).with_quota(quota);
                let fit = provider_fit::evaluate(
                    &facts,
                    &provider_fit::Requirement {
                        tokens: Some(grant.reservation_tokens),
                        ..provider_fit::Requirement::default()
                    },
                );
                return Decision::Chosen {
                    model_id: entry.id.clone(),
                    grant,
                    reason: Box::new(ChoiceReason {
                        preference: candidate.preference,
                        price_class: entry.price_class,
                        // The derived answer, so the chosen-model line describes the same fact the
                        // runtime acts on.
                        local: crate::providers::model_locality(catalog, entry)
                            .locality
                            .is_on_device(),
                        fit,
                        estimated_cost_microusd: estimate(entry),
                        remaining_credit_microusd: entry.remaining_credit(now),
                        equivalent: candidate.equivalent.clone(),
                    }),
                    skipped,
                };
            }
            Admission::Refused(reason) => {
                if let Some(until) = recovery_at(&reason, entry, ledger, now) {
                    recoveries.push(until);
                }
                skipped.push(Skipped {
                    model_id: entry.id.clone(),
                    reason,
                });
            }
        }
    }
    Decision::Unavailable {
        task: workload.task.clone(),
        action: route.on_exhausted,
        until: recoveries.into_iter().min(),
        skipped,
    }
}

/// The candidates for one route, in the order they will be offered.
///
/// Extracted so [`choose`] and [`candidates`] cannot disagree about the order: the fallback chain a
/// caller walks after a provider fails is the sequence the router itself would have considered.
fn ordered<'a>(
    catalog: &'a ModelCatalog,
    ledger: &QuotaLedger,
    workload: &Workload,
    now: i64,
    route: &RoutingPreference,
) -> Vec<Candidate<'a>> {
    let mut order = candidate_order(catalog, route, ledger, workload, now);
    if route.prefer_lower_cost {
        let estimate = |model: &ModelProfile| {
            let request = candidate_requirement(model, workload);
            model
                .prices_at(now)
                .estimate(request.prompt_tokens, 0, request.max_output_tokens)
        };
        order.sort_by_key(|candidate| {
            let cost = estimate(candidate.model);
            (
                std::cmp::Reverse(candidate.model.priority),
                candidate.equivalent.is_none(),
                // Ordering never changes the owner's preference, but a genuinely on-device model is
                // preferred when everything else ties.
                !crate::providers::model_locality(catalog, candidate.model)
                    .locality
                    .is_on_device(),
                cost.is_none(),
                cost,
            )
        });
    }
    order
}

/// One candidate the router would consider for a workload, with what admission says about it.
///
/// [`choose`] answers "which model runs this request". This answers the two questions a single
/// decision cannot: **what comes next if that provider fails**, and **why every alternative was
/// refused**. A caller that recovers from a failed provider walks this list in order instead of
/// inventing an order of its own, so a fallback can never quietly prefer a model the owner ranked
/// lower than one that is still eligible.
///
/// Order is the same one [`choose`] uses, including `prefer_equivalent` and cost-aware ordering.
/// Nothing here is reserved, dialed or remembered.
#[derive(Clone, Debug)]
pub struct Eligible {
    /// The catalogue model id.
    pub model_id: String,
    /// The connection it resolves through, when the catalogue can resolve it at all.
    pub connection_id: Option<String>,
    /// Whether inference would run on this machine, derived from evidence rather than read from a
    /// stored flag (see [`crate::locality`]).
    pub local: bool,
    /// The owner's position for this candidate in the route.
    pub preference: usize,
    /// What admission decided about it for this workload.
    pub admission: Admission,
}

/// Every candidate for this workload, in order, with admission's verdict on each.
///
/// The list is empty when the catalogue has no route for the task: nothing may be sent implicitly,
/// which is the same answer [`choose`] gives as [`Decision::NoRoute`].
pub fn candidates(
    catalog: &ModelCatalog,
    ledger: &QuotaLedger,
    workload: &Workload,
    now: i64,
) -> Vec<Eligible> {
    let Some(route) = route_for(catalog, &workload.task) else {
        return Vec::new();
    };
    ordered(catalog, ledger, workload, now, route)
        .into_iter()
        .map(|candidate| {
            let entry = candidate.model;
            Eligible {
                model_id: entry.id.clone(),
                connection_id: crate::providers::resolve(catalog, &entry.id)
                    .ok()
                    .map(|resolved| resolved.connection_id.clone()),
                local: crate::providers::model_locality(catalog, entry)
                    .locality
                    .is_on_device(),
                preference: candidate.preference,
                admission: candidate_admission(catalog, ledger, entry, workload, now),
            }
        })
        .collect()
}

/// The ordered candidate list for one route, after applying `prefer_equivalent`.
struct Candidate<'a> {
    model: &'a ModelProfile,
    /// Position in the owner's list, kept even when the order is adjusted.
    preference: usize,
    /// `Some((group, exhausted model))` when this candidate was promoted for equivalence.
    equivalent: Option<(String, String)>,
}

fn candidate_order<'a>(
    catalog: &'a ModelCatalog,
    route: &RoutingPreference,
    ledger: &QuotaLedger,
    workload: &Workload,
    now: i64,
) -> Vec<Candidate<'a>> {
    let by_id = |id: &str| catalog.models.iter().find(|model| model.id == id);
    let mut order: Vec<Candidate<'a>> = route
        .model_ids
        .iter()
        .enumerate()
        .filter_map(|(preference, id)| {
            by_id(id).map(|model| Candidate {
                model,
                preference,
                equivalent: None,
            })
        })
        .collect();
    if !route.prefer_equivalent || order.len() < 2 {
        return order;
    }
    // Only the primary can trigger the equivalence rule, and only when it is unavailable: a
    // qualified binding that works needs no substitute.
    let primary = &order[0];
    let Some(group) = primary.model.equivalence_group.clone() else {
        return order;
    };
    if eligible(catalog, ledger, primary.model, workload, now) {
        return order;
    }
    let exhausted = primary.model.id.clone();
    // Stable partition: equivalents first, everything else keeps the owner's order.
    order[1..].sort_by_key(|candidate| {
        if candidate.model.equivalence_group.as_ref() == Some(&group) {
            0
        } else {
            1
        }
    });
    for candidate in order.iter_mut().skip(1) {
        if candidate.model.equivalence_group.as_ref() == Some(&group) {
            candidate.equivalent = Some((group.clone(), exhausted.clone()));
        }
    }
    order
}

/// The requirement one candidate is judged against.
///
/// The output reserve is the *model's* own limit when the catalogue states one: a workload asking
/// for at most 1 024 tokens may be served by a model that can only produce 256, and refusing it
/// for being smaller would rule out the cheapest qualified candidate. Only when the model does not
/// state a limit does the workload's ceiling stand in for it.
fn candidate_requirement(model: &ModelProfile, workload: &Workload) -> Requirement {
    let ceiling = match model.max_output_tokens {
        Some(limit) => workload.max_output_tokens.min(limit),
        None => workload.max_output_tokens,
    };
    Requirement {
        model_id: model.id.clone(),
        task: workload.task.clone(),
        prompt_tokens: workload.prompt_tokens,
        max_output_tokens: ceiling,
        requires: workload.requires.clone(),
        allow_remote: workload.allow_remote,
        context_tokens: None,
    }
}

/// True when this model may run the workload right now. Used only to decide whether the
/// equivalence rule applies, so the full decision is still made by `admission::admit`.
fn eligible(
    catalog: &ModelCatalog,
    ledger: &QuotaLedger,
    model: &ModelProfile,
    workload: &Workload,
    now: i64,
) -> bool {
    candidate_admission(catalog, ledger, model, workload, now).is_admitted()
}

fn candidate_admission(
    catalog: &ModelCatalog,
    ledger: &QuotaLedger,
    model: &ModelProfile,
    workload: &Workload,
    now: i64,
) -> Admission {
    let verdict = admission::admit(
        catalog,
        ledger,
        &candidate_requirement(model, workload),
        now,
    );
    if verdict.is_admitted()
        && !catalog.connections.is_empty()
        && let Err(error) = crate::providers::resolve(catalog, &model.id)
    {
        return Admission::Refused(Refusal::Unresolvable(error));
    }
    verdict
}

/// The route the owner wrote for `task`, or the `default` route when there is no exact match.
fn route_for<'a>(catalog: &'a ModelCatalog, task: &str) -> Option<&'a RoutingPreference> {
    catalog
        .routes
        .iter()
        .find(|route| route.task == task)
        .or_else(|| catalog.routes.iter().find(|route| route.task == "default"))
}

/// The earliest honest recovery after a refusal, when there is one.
///
/// A provider wait names its own time. An exhausted window names its known rollover. Everything
/// else (an unconfigured model, a missing capability, an unknown allowance) recovers at no time
/// the router can promise, so it contributes nothing rather than a guess.
fn recovery_at(
    reason: &Refusal,
    model: &ModelProfile,
    ledger: &QuotaLedger,
    now: i64,
) -> Option<i64> {
    match reason {
        Refusal::ModelWaiting { until } | Refusal::QuotaWaiting { until, .. } => {
            Some((*until).max(now))
        }
        Refusal::QuotaExceeded { quota_id, .. } => {
            let _ = model;
            match ledger.remaining(quota_id, now) {
                Remaining::Known {
                    reset_at: Some(reset),
                    ..
                } => Some(reset),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_catalog::{Capability, ModelProfile, QuotaPeriod, QuotaWindow, TokenQuota};
    use crate::providers::{ProviderConnection, ProviderKind};

    const NOON: i64 = 1_795_780_800;

    #[test]
    fn a_cost_aware_route_respects_scope_priority_and_the_active_rate() {
        use crate::model_catalog::{PeakPricing, TokenPrices};
        let mut catalog = catalog();
        let now = 12 * 60 * 60;
        catalog.routes[0].prefer_lower_cost = true;
        catalog
            .models
            .iter_mut()
            .for_each(|model| model.quota_ids.clear());
        let remote = &mut catalog.models[1];
        remote.prices = TokenPrices {
            input: Some(5_000_000),
            cached_input: Some(50_000),
            output: Some(5_000_000),
        };
        remote.peak_prices = Some(PeakPricing {
            start_minute_utc: 12 * 60,
            end_minute_utc: 13 * 60,
            prices: TokenPrices {
                input: Some(15_000_000),
                output: Some(15_000_000),
                ..TokenPrices::default()
            },
        });
        catalog.models[2].prices = TokenPrices {
            input: Some(10_000_000),
            output: Some(10_000_000),
            ..TokenPrices::default()
        };
        let ledger = ledger(&catalog);
        let mut workload = Workload::text("chat", 100, 100);
        assert_eq!(
            choose(&catalog, &ledger, &workload, now).model_id(),
            Some("small-local")
        );
        workload.allow_remote = true;
        catalog.models[0].enabled = false;
        assert_eq!(
            choose(&catalog, &ledger, &workload, now - 1).model_id(),
            Some("small-remote")
        );
        assert_eq!(
            choose(&catalog, &ledger, &workload, now).model_id(),
            Some("other-remote")
        );
        catalog.models[1].priority = 5;
        let Decision::Chosen { reason, .. } = choose(&catalog, &ledger, &workload, now) else {
            panic!("a manually preferred provider should remain eligible");
        };
        assert_eq!(reason.preference, 2);
        assert_eq!(reason.estimated_cost_microusd, Some(3_000));
    }

    #[test]
    fn provider_capacity_and_current_credit_are_used_at_admission() {
        use crate::model_catalog::{CreditBalance, TokenPrices};
        let mut catalog = catalog();
        let ledger = ledger(&catalog);
        catalog.models[0].provider_context_tokens = Some(150);
        let mut workload = chat();
        workload.allow_remote = true;
        assert!(matches!(
            choose(&catalog, &ledger, &workload, NOON).skipped()[0].reason,
            Refusal::ContextTooSmall { available: 150, .. }
        ));
        let model = &mut catalog.models[2];
        model.prices = TokenPrices {
            input: Some(5_000_000),
            output: Some(5_000_000),
            cached_input: Some(10_000),
        };
        assert_eq!(model.prices.estimate(100, 25, 100), Some(876));
        model.credit = Some(CreditBalance {
            remaining_microusd: 500,
            observed_at: NOON,
            valid_until: NOON + 60,
        });
        let decision = choose(&catalog, &ledger, &workload, NOON);
        assert_eq!(decision.model_id(), Some("small-remote"));
        assert!(matches!(
            decision.skipped()[1].reason,
            Refusal::InsufficientCredit { .. }
        ));
        let Decision::Chosen { reason, .. } = choose(&catalog, &ledger, &workload, NOON + 60)
        else {
            panic!("an expired balance is unknown");
        };
        assert_eq!(reason.estimated_cost_microusd, Some(1_000));
        assert_eq!(reason.remaining_credit_microusd, None);
    }

    /// A catalogue with a local small model, an equivalent remote binding and an unrelated remote
    /// model, all drawing on one hourly pool.
    fn catalog() -> ModelCatalog {
        let connection = |id: &str, url: &str| ProviderConnection {
            id: id.into(),
            kind: ProviderKind::Ollama,
            base_url: url.into(),
            executable: None,
            models_dir: None,
            startup: None,
            account: None,
            quota_group: None,
            account_group: None,
            enabled: true,
        };
        ModelCatalog {
            connections: vec![
                connection("here", "http://127.0.0.1:11434"),
                connection("there", "http://models.example.com:11434"),
            ],
            quotas: vec![TokenQuota {
                id: "pool".into(),
                tokens: 1_000,
                period: QuotaPeriod::Hour,
                window: QuotaWindow::Rolling,
            }],
            models: vec![
                ModelProfile {
                    id: "small-local".into(),
                    connection_id: "here".into(),
                    model_id: "small:1b".into(),
                    enabled: true,
                    local: true,
                    equivalence_group: Some("verified-small".into()),
                    price_class: Some(0),
                    context_tokens: Some(8_192),
                    capabilities: [Capability::Text].into_iter().collect(),
                    quota_ids: vec!["pool".into()],
                    ..ModelProfile::default()
                },
                ModelProfile {
                    id: "small-remote".into(),
                    connection_id: "there".into(),
                    model_id: "small:1b".into(),
                    enabled: true,
                    local: false,
                    equivalence_group: Some("verified-small".into()),
                    price_class: Some(1),
                    capabilities: [Capability::Text].into_iter().collect(),
                    quota_ids: vec!["pool".into()],
                    ..ModelProfile::default()
                },
                ModelProfile {
                    id: "other-remote".into(),
                    connection_id: "there".into(),
                    model_id: "other:70b".into(),
                    enabled: true,
                    local: false,
                    price_class: Some(3),
                    capabilities: [Capability::Text, Capability::ToolCalling]
                        .into_iter()
                        .collect(),
                    quota_ids: vec!["pool".into()],
                    ..ModelProfile::default()
                },
                ModelProfile {
                    id: "vision-local".into(),
                    connection_id: "here".into(),
                    model_id: "vision:2b".into(),
                    enabled: true,
                    local: true,
                    capabilities: [Capability::Text, Capability::ImageInput]
                        .into_iter()
                        .collect(),
                    ..ModelProfile::default()
                },
            ],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: vec![
                    "small-local".into(),
                    "other-remote".into(),
                    "small-remote".into(),
                ],
                on_exhausted: ExhaustedAction::Ask,
                ..RoutingPreference::default()
            }],
        }
    }

    fn ledger(catalog: &ModelCatalog) -> QuotaLedger {
        QuotaLedger::new(&catalog.quotas).unwrap()
    }

    fn chat() -> Workload {
        Workload::text("chat", 100, 100)
    }

    #[test]
    fn the_first_eligible_model_in_the_owner_order_is_chosen() {
        let catalog = catalog();
        let ledger = ledger(&catalog);
        let decision = choose(&catalog, &ledger, &chat(), NOON);
        let Decision::Chosen {
            model_id,
            reason,
            skipped,
            grant,
        } = decision.clone()
        else {
            panic!("a local model within the pool is chosen, got {decision:?}");
        };
        assert_eq!(model_id, "small-local");
        assert_eq!(reason.preference, 0);
        assert_eq!(reason.price_class, Some(0));
        assert!(reason.local);
        assert_eq!(reason.equivalent, None);
        assert!(skipped.is_empty(), "the first candidate was eligible");
        assert_eq!(grant.reservation_tokens, 200);
        assert_eq!(grant.connection_id, "here");
        // The decision is deterministic and reserves nothing.
        assert_eq!(choose(&catalog, &ledger, &chat(), NOON), decision);
        assert!(ledger.outstanding().is_empty());
    }

    #[test]
    fn a_disabled_or_incapable_model_is_skipped_with_its_reason() {
        let mut catalog = catalog();
        catalog.models[0].enabled = false;
        let quota_ledger = ledger(&catalog);
        // The owner authorised egress, so the remote candidates are eligible.
        let mut workload = chat();
        workload.allow_remote = true;
        let Decision::Chosen {
            model_id,
            skipped,
            reason,
            ..
        } = choose(&catalog, &quota_ledger, &workload, NOON)
        else {
            panic!("the next candidate runs");
        };
        assert_eq!(model_id, "other-remote");
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].model_id, "small-local");
        assert_eq!(skipped[0].reason, Refusal::Disabled("small-local".into()));
        assert_eq!(reason.preference, 1, "the owner's position is reported");
        // A workload a candidate cannot satisfy is skipped for that reason. Only models the owner
        // listed are candidates, so the vision model joins the route to take part.
        let mut catalog = catalog.clone();
        catalog.models[0].enabled = true;
        catalog.routes[0].model_ids.push("vision-local".into());
        let quota_ledger = ledger(&catalog);
        let mut vision = chat();
        vision.requires = [Capability::ImageInput].into_iter().collect();
        let Decision::Chosen {
            model_id, skipped, ..
        } = choose(&catalog, &quota_ledger, &vision, NOON)
        else {
            panic!("the vision model runs");
        };
        assert_eq!(model_id, "vision-local");
        assert_eq!(skipped.len(), 3, "every unqualified candidate was examined");
        assert_eq!(
            skipped[0].reason,
            Refusal::MissingCapability(Capability::ImageInput)
        );
    }

    #[test]
    fn price_and_locality_never_reorder_the_owner_preference() {
        let mut catalog = catalog();
        let ledger = ledger(&catalog);
        // The owner listed the expensive remote model first; the router keeps that order.
        catalog.routes[0].model_ids = vec!["other-remote".into(), "small-local".into()];
        let mut workload = chat();
        workload.allow_remote = true;
        let Decision::Chosen {
            model_id, reason, ..
        } = choose(&catalog, &ledger, &workload, NOON)
        else {
            panic!("the first listed model wins");
        };
        assert_eq!(model_id, "other-remote");
        assert_eq!(reason.price_class, Some(3), "the price is shown, not used");
        assert!(!reason.local);
    }

    #[test]
    fn an_equivalent_binding_is_preferred_once_the_primary_is_unavailable() {
        let mut catalog = catalog();
        let ledger = ledger(&catalog);
        // The primary is switched off, so the search moves on — the pool still has room, which is
        // what separates this rule from an exhausted budget.
        catalog.models[0].enabled = false;
        catalog.routes[0].prefer_equivalent = true;
        let mut workload = chat();
        workload.allow_remote = true;
        let Decision::Chosen {
            model_id,
            reason,
            skipped,
            ..
        } = choose(&catalog, &ledger, &workload, NOON)
        else {
            panic!("a candidate still runs");
        };
        assert_eq!(
            model_id, "small-remote",
            "the verified equivalent is promoted over the unrelated model"
        );
        assert_eq!(
            reason.equivalent,
            Some(("verified-small".to_string(), "small-local".to_string())),
            "the choice names the group and what it substituted for"
        );
        assert_eq!(reason.preference, 2, "its owner position is still reported");
        assert!(
            skipped.iter().any(|skip| skip.model_id == "small-local"),
            "the exhausted primary is explained, not hidden"
        );
        // Without the switch the owner's order is followed instead.
        catalog.routes[0].prefer_equivalent = false;
        let Decision::Chosen { model_id, .. } = choose(&catalog, &ledger, &workload, NOON) else {
            panic!("a candidate still runs");
        };
        assert_eq!(model_id, "other-remote");
    }

    #[test]
    fn an_exhausted_route_reports_the_earliest_recovery_it_can_name() {
        let mut catalog = catalog();
        let mut ledger = ledger(&catalog);
        ledger
            .reserve("spend", &["pool".to_string()], 1_000, NOON)
            .unwrap();
        ledger.settle("spend", Some(1_000)).unwrap();
        catalog.routes[0].model_ids = vec!["small-local".into()];
        catalog.routes[0].on_exhausted = ExhaustedAction::Wait;
        let decision = choose(&catalog, &ledger, &chat(), NOON);
        let Decision::Unavailable {
            action,
            until,
            skipped,
            task,
        } = decision
        else {
            panic!("nothing is eligible, got {decision:?}");
        };
        assert_eq!(task, "chat");
        assert_eq!(action, ExhaustedAction::Wait);
        assert_eq!(
            until,
            Some(NOON + 3_600),
            "the window's own rollover is the honest answer"
        );
        assert_eq!(skipped.len(), 1);
        assert!(matches!(skipped[0].reason, Refusal::QuotaExceeded { .. }));
    }

    #[test]
    fn a_provider_wait_is_reported_as_the_recovery_time() {
        let mut catalog = catalog();
        let mut ledger = ledger(&catalog);
        ledger.record_rate_limit(&admission::model_scope("small-local"), Some(120), NOON);
        catalog.routes[0].model_ids = vec!["small-local".into()];
        let Decision::Unavailable { until, .. } = choose(&catalog, &ledger, &chat(), NOON) else {
            panic!("the only candidate is waiting");
        };
        assert_eq!(until, Some(NOON + 120));
    }

    #[test]
    fn an_unknown_recovery_is_not_invented() {
        let mut catalog = catalog();
        catalog.routes[0].model_ids = vec!["small-local".into()];
        catalog.quotas[0].window = QuotaWindow::ProviderDefined;
        let ledger = QuotaLedger::new(&catalog.quotas).unwrap();
        let Decision::Unavailable { until, skipped, .. } = choose(&catalog, &ledger, &chat(), NOON)
        else {
            panic!("an unknown allowance is not usable");
        };
        assert_eq!(until, None, "an unknown reset is not a promise");
        assert!(matches!(
            skipped[0].reason,
            Refusal::UnknownRemaining { .. }
        ));
    }

    #[test]
    fn the_owner_action_decides_what_happens_when_nothing_is_eligible() {
        let mut catalog = catalog();
        let ledger = ledger(&catalog);
        catalog.routes[0].model_ids = vec!["small-local".into()];
        catalog.models[0].enabled = false;
        for action in [
            ExhaustedAction::Ask,
            ExhaustedAction::Wait,
            ExhaustedAction::Fallback,
        ] {
            catalog.routes[0].on_exhausted = action;
            let Decision::Unavailable {
                action: decided, ..
            } = choose(&catalog, &ledger, &chat(), NOON)
            else {
                panic!("nothing is eligible");
            };
            assert_eq!(decided, action, "the owner's choice is reported unchanged");
        }
    }

    #[test]
    fn the_candidate_list_is_the_route_order_with_each_verdict() {
        let catalog = catalog();
        let ledger = ledger(&catalog);
        // A private workload: the two remote bindings are refused for egress, not for being last.
        let listed = candidates(&catalog, &ledger, &chat(), NOON);
        let ids: Vec<&str> = listed.iter().map(|item| item.model_id.as_str()).collect();
        assert_eq!(ids, ["small-local", "other-remote", "small-remote"]);
        assert!(listed[0].admission.is_admitted(), "the local model may run");
        assert!(matches!(
            listed[1].admission,
            Admission::Refused(Refusal::RemoteNotAuthorized)
        ));
        assert!(!listed[1].local && listed[0].local);
        // The order is the owner's, not the price's: this route is not cost-aware.
        assert_eq!(
            listed
                .iter()
                .map(|item| item.preference)
                .collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }

    #[test]
    fn a_candidate_names_the_connection_it_would_use() {
        let catalog = catalog();
        let ledger = ledger(&catalog);
        let listed = candidates(&catalog, &ledger, &chat(), NOON);
        let by_id = |id: &str| {
            listed
                .iter()
                .find(|item| item.model_id == id)
                .unwrap_or_else(|| panic!("{id} should be listed"))
        };
        assert_eq!(by_id("small-local").connection_id.as_deref(), Some("here"));
        assert_eq!(
            by_id("small-remote").connection_id.as_deref(),
            Some("there")
        );
        // A disabled connection leaves its models unresolvable, and the list says so rather than
        // guessing which endpoint they used to mean.
        let mut disabled = catalog.clone();
        disabled.connections[1].enabled = false;
        let mut open = chat();
        open.allow_remote = true;
        let listed = candidates(&disabled, &ledger, &open, NOON);
        let remote = listed
            .iter()
            .find(|item| item.model_id == "small-remote")
            .unwrap();
        assert_eq!(remote.connection_id, None);
        assert!(
            matches!(
                remote.admission,
                Admission::Refused(Refusal::Unresolvable(_))
            ),
            "{:?}",
            remote.admission
        );
    }

    #[test]
    fn the_candidate_list_agrees_with_the_decision_it_explains() {
        // Whichever model `choose` picks is the first admitted candidate in the list, in every
        // shape of the fixture: the two answers cannot drift apart.
        let mut catalogue = catalog();
        let contexts = [Some(8_192), Some(150)];
        for context in contexts {
            for allow_remote in [false, true] {
                for enabled in [true, false] {
                    catalogue.models[0].provider_context_tokens = context;
                    catalogue.models[0].enabled = enabled;
                    let ledger = ledger(&catalogue);
                    let mut workload = chat();
                    workload.allow_remote = allow_remote;
                    let decision = choose(&catalogue, &ledger, &workload, NOON);
                    let listed = candidates(&catalogue, &ledger, &workload, NOON);
                    let first = listed
                        .iter()
                        .find(|item| item.admission.is_admitted())
                        .map(|item| item.model_id.clone());
                    assert_eq!(
                        decision.model_id().map(str::to_string),
                        first,
                        "context {context:?}, remote {allow_remote}, enabled {enabled}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_task_with_no_route_has_no_candidates_to_fall_back_to() {
        let catalog = catalog();
        let ledger = ledger(&catalog);
        let mut workload = chat();
        workload.task = "unrouted".into();
        assert!(candidates(&catalog, &ledger, &workload, NOON).is_empty());
        assert!(matches!(
            choose(&catalog, &ledger, &workload, NOON),
            Decision::NoRoute { .. }
        ));
    }

    #[test]
    fn a_workload_with_no_route_gets_no_model() {
        let catalog = catalog();
        let ledger = ledger(&catalog);
        let Decision::NoRoute { task, .. } =
            choose(&catalog, &ledger, &Workload::text("coding", 10, 10), NOON)
        else {
            panic!("an unlisted workload has no candidates");
        };
        assert_eq!(task, "coding");
    }

    #[test]
    fn the_default_route_covers_a_workload_the_owner_did_not_name() {
        let mut catalog = catalog();
        let ledger = ledger(&catalog);
        catalog.routes.push(RoutingPreference {
            task: "default".into(),
            model_ids: vec!["small-local".into()],
            ..RoutingPreference::default()
        });
        let Decision::Chosen { model_id, .. } = choose(
            &catalog,
            &ledger,
            &Workload::text("translation", 10, 10),
            NOON,
        ) else {
            panic!("the default route answers for unnamed workloads");
        };
        assert_eq!(model_id, "small-local");
    }

    #[test]
    fn a_remote_candidate_is_skipped_when_egress_is_not_authorised() {
        let mut catalog = catalog();
        let ledger = ledger(&catalog);
        catalog.models[0].enabled = false;
        catalog.routes[0].model_ids = vec!["small-local".into(), "other-remote".into()];
        let Decision::Unavailable { skipped, .. } = choose(&catalog, &ledger, &chat(), NOON) else {
            panic!("a remote model is not used without permission");
        };
        assert_eq!(skipped.len(), 2);
        assert_eq!(skipped[1].reason, Refusal::RemoteNotAuthorized);
    }
}
