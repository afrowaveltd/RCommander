//! User-owned model catalogue and routing preferences (Phase 16.20).
//!
//! Metadata only: no network calls, credentials, quota accounting or execution. A runtime must
//! validate the catalogue and enforce privacy and budgets before dispatch — the durable token
//! ledger lives in [`crate::quota`], the admit/refuse verdict in [`crate::admission`], and
//! connections plus model discovery in [`crate::providers`].
//!
//! Two kinds of field live side by side here, and the difference matters:
//!
//! * **Owner decisions** — everything a person chose: enabled, locality, price class, quotas,
//!   equivalence group, routing order. Discovery never writes these.
//! * **Observed evidence** — [`ObservedMetadata`], recorded when a provider listed the model.
//!   It is provenance, not permission: it can widen the *interface features* a model offers, and
//!   it never implies a price, a locality, a quota or a grant.

use crate::providers::{ProviderConnection, ProviderKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::num::NonZeroU64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Text,
    Coding,
    Reasoning,
    Translation,
    ToolCalling,
    ImageInput,
    ImageOutput,
    AudioInput,
    AudioOutput,
    Embeddings,
    StructuredOutput,
}

/// What a provider advertised about one of its models, and when.
///
/// This is evidence with a date, kept next to the owner's decisions rather than mixed into them:
/// a capability listed here may be used by admission (it is a provider's own statement about its
/// interface), while price, locality and quotas stay owner-only. An unrecognised advertised name
/// is kept verbatim so a person can see what the provider claims instead of the catalogue silently
/// rounding it away.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObservedMetadata {
    /// Unix seconds when the provider listed this model.
    pub observed_at: i64,
    /// Advertised interface features with a catalogue meaning.
    pub capabilities: BTreeSet<Capability>,
    /// Advertised names with no catalogue meaning, kept as evidence.
    pub unmapped: BTreeSet<String>,
    /// Advertised parameter count as text; never a quality score.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters: Option<String>,
    /// Advertised size on disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Effective token window reported in the same model listing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<NonZeroU64>,
    /// The artifact revision the provider reported, when it reported one.
    ///
    /// Kept so a later observation can say whether the artifact changed: an update that alters this digest
    /// is a different model for every purpose evidence is used for, even though the identifier is the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// What an explicit capability check measured for one binding, and when.
///
/// This is evidence, not permission. It is written only when the owner presses **Check** in the
/// generation settings, and it never widens a limit: the architecture maximum alone cannot establish
/// the effective window, the measured window is what the runtime reported at that moment, and the
/// output cap is the provider's own ceiling when it states one. A check that found nothing still
/// records `probed_at`, because "checked, nothing known" is a different fact from "never checked".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbedCapacity {
    /// The model's own architectural maximum, when the runtime can detect it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architecture_context: Option<u64>,
    /// The effective window the runtime reported during the check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_context: Option<u64>,
    /// The provider's output ceiling during the check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_generated: Option<u64>,
    /// Unix seconds when the check ran.
    pub probed_at: i64,
}

/// Rates in millionths of a US dollar per million tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenPrices {
    pub input: Option<u64>,
    pub cached_input: Option<u64>,
    pub output: Option<u64>,
}

impl TokenPrices {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Round the quoted maximum up to one millionth of a dollar. Absent rates
    /// are immaterial only for categories with no tokens.
    pub fn estimate(self, input: u64, cached: u64, output: u64) -> Option<u64> {
        let cached = cached.min(input);
        let charge = |tokens: u64, rate: Option<u64>| {
            if tokens == 0 {
                Some(0)
            } else {
                Some(u128::from(tokens) * u128::from(rate?))
            }
        };
        let total = charge(input - cached, self.input)?
            .saturating_add(charge(cached, self.cached_input)?)
            .saturating_add(charge(output, self.output)?);
        Some(u64::try_from(total.div_ceil(1_000_000)).unwrap_or(u64::MAX))
    }
}

/// One daily peak window in UTC. The base rates apply outside this window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeakPricing {
    pub start_minute_utc: u16,
    pub end_minute_utc: u16,
    pub prices: TokenPrices,
}

impl PeakPricing {
    fn active(&self, now: i64) -> bool {
        let minute = (now.rem_euclid(86_400) / 60) as u16;
        if self.start_minute_utc <= self.end_minute_utc {
            (self.start_minute_utc..self.end_minute_utc).contains(&minute)
        } else {
            minute >= self.start_minute_utc || minute < self.end_minute_utc
        }
    }
}

/// A time-bounded balance observed for the account used by this model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditBalance {
    pub remaining_microusd: u64,
    pub observed_at: i64,
    pub valid_until: i64,
}

/// Unknown means unknown, not supported and not a zero cost.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelProfile {
    /// Stable local catalogue ID; provider and model names can overlap.
    pub id: String,
    /// Reference to a configured provider connection, not a URL or secret.
    pub connection_id: String,
    pub model_id: String,
    /// Owner-verified equivalence group; never infer from names alone.
    pub equivalence_group: Option<String>,
    pub enabled: bool,
    /// An explicit owner statement about this model's locality, when one exists.
    ///
    /// Automatic detection needs no statement. This is for the two cases a person knows better than the
    /// evidence: a provider this build cannot classify, and a model that must be kept out of local use.
    /// It can always restrict; see [`crate::locality::OwnerLocality`] for why asserting on-device
    /// inference is only honoured where the endpoint is on this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locality_override: Option<crate::locality::OwnerLocality>,
    /// Legacy manual classification, kept so an old profile still loads.
    ///
    /// Locality is **derived** from evidence now ([`crate::locality`]), so this field is no longer a
    /// requirement and no longer read as a claim of remoteness: `false` was the default for every model
    /// the application discovered, so it never meant "remote". A stored `true` is honoured as an
    /// owner's earlier statement where nothing stronger contradicts it, and is written by the reviewed
    /// setup paths once a model has been verified.
    pub local: bool,
    /// Owner-defined relative price, 0..=5; None means not classified.
    pub price_class: Option<u8>,
    /// Effective context limit for this configured model, not parameter count.
    pub context_tokens: Option<u64>,
    /// Separately recorded provider context capacity for this binding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_context_tokens: Option<u64>,
    #[serde(skip_serializing_if = "TokenPrices::is_empty")]
    pub prices: TokenPrices,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_prices: Option<PeakPricing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit: Option<CreditBalance>,
    /// Higher values are preferred by cost-aware routes. Explicit ordered routes keep their order.
    pub priority: i32,
    pub max_output_tokens: Option<u64>,
    pub capabilities: BTreeSet<Capability>,
    /// Human-selected specialties; distinct from verified interface features.
    pub specialties: BTreeSet<String>,
    /// Multiple limits may apply; accounts can share a quota across models.
    pub quota_ids: Vec<String>,
    /// What the provider last advertised, when it was ever asked. `None` means no evidence: the
    /// entry is entirely the owner's, or the provider has not been listed yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<ObservedMetadata>,
    /// What the provider last said about *where its weights are*, when it was ever asked.
    ///
    /// This is a different fact from [`Self::observed`] and from the configuration: a listing says which
    /// models exist, this says where their inference runs, and `None` means the question was never put to
    /// the provider. It is stored so a settings view can tell "this follows from your configuration" from
    /// "the provider confirmed it at 12:04" **without** making a request merely to open a window, and so
    /// the classification always uses the freshest evidence there is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_locality: Option<crate::locality::RuntimeLocality>,
    /// When a verified removal took this model off the provider (Unix seconds).
    ///
    /// The entry itself is kept: it holds the owner's price, quotas, capabilities and route decisions, and a
    /// reinstall must not have to rediscover them. It is set together with `enabled: false`, so a removed
    /// model cannot be selected for immediate inference while its history survives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<i64>,
    /// What the last explicit capability check measured for this binding.
    ///
    /// `None` means no check has run or the evidence was invalidated; it is not a claim that the model
    /// has no limits. A new artifact digest or a rebound connection clears it, because the previous
    /// measurement described a different thing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probed: Option<ProbedCapacity>,
}

impl ModelProfile {
    /// Keep a separately recorded provider cap when it is narrower than the latest listing.
    ///
    /// A probed effective window is included: an explicit capability check (for example on a
    /// local Ollama model whose `/api/tags` listing has no context field) recorded the window
    /// the runtime actually reported in `/api/ps`. The architecture ceiling alone is never
    /// treated as the effective window.
    pub fn reported_context_tokens(&self) -> Option<u64> {
        let listed = self.observed.as_ref().and_then(|seen| seen.context_tokens);
        let probed = self
            .probed
            .as_ref()
            .and_then(|probe| probe.effective_context)
            .filter(|tokens| *tokens > 0);
        self.provider_context_tokens
            .into_iter()
            .chain(listed.map(NonZeroU64::get))
            .chain(probed)
            .min()
    }

    /// Respect the smaller of the configured limit and the recorded provider capacity.
    pub fn effective_context_tokens(&self) -> Option<u64> {
        self.context_tokens
            .into_iter()
            .chain(self.reported_context_tokens())
            .min()
    }

    pub fn prices_at(&self, now: i64) -> TokenPrices {
        self.peak_prices
            .as_ref()
            .filter(|peak| peak.active(now))
            .map_or(self.prices, |peak| peak.prices)
    }

    pub fn remaining_credit(&self, now: i64) -> Option<u64> {
        self.credit
            .as_ref()
            .filter(|credit| (credit.observed_at..credit.valid_until).contains(&now))
            .map(|credit| credit.remaining_microusd)
    }

    /// Capabilities a workload may rely on: what the owner declared plus what the provider
    /// advertised. Advertised interface features are evidence; price, locality and quotas are not.
    pub fn effective_capabilities(&self) -> BTreeSet<Capability> {
        let mut capabilities = self.capabilities.clone();
        if let Some(observed) = &self.observed {
            capabilities.extend(observed.capabilities.iter().copied());
        }
        capabilities
    }

    /// True when the provider confirmed the model offers `capability`.
    pub fn advertises(&self, capability: Capability) -> bool {
        self.observed
            .as_ref()
            .is_some_and(|observed| observed.capabilities.contains(&capability))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaPeriod {
    Hour,
    Day,
    Week,
    #[default]
    Month,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaWindow {
    Rolling,
    Calendar,
    #[default]
    ProviderDefined,
}

/// A configured limit, not a statement of current remaining allowance.
/// Reset rules, shared usage and provider-reported counters belong to the ledger.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenQuota {
    pub id: String,
    pub tokens: u64,
    pub period: QuotaPeriod,
    pub window: QuotaWindow,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExhaustedAction {
    #[default]
    Ask,
    Wait,
    Fallback,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutingPreference {
    /// Workload/role identifier, e.g. "translation" or "default".
    pub task: String,
    /// Ordered catalogue IDs, never implicit cross-provider fallback.
    pub model_ids: Vec<String>,
    /// Let task eligibility, owner priority, locality and measured rates order this route.
    pub prefer_lower_cost: bool,
    pub on_exhausted: ExhaustedAction,
    /// Prefer a qualified, explicitly listed equivalent binding on fallback.
    pub prefer_equivalent: bool,
    /// Optional aggregate token ceiling for temporary fallback; not a reservation.
    pub fallback_token_budget: Option<u64>,
    /// At the next safe checkpoint, prefer the original binding after recovery.
    pub return_to_primary: bool,
    /// The owner pinned this route, so an automatic proposal must leave it alone.
    ///
    /// A lock is the owner's decision about one responsibility — the one thing an automatic assignment
    /// may not optimise away. It is stored here, with the route, rather than in a second store: a locked
    /// route and a route a proposal produced are the same kind of record.
    #[serde(default, skip_serializing_if = "is_false")]
    pub locked: bool,
    /// The reasoning setting this route's work should run with, where the provider documents one.
    ///
    /// `None` means "no opinion": the model's own preference or the provider's default applies. It is
    /// never invented for a provider without a documented control (`crate::generation`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<crate::generation::ReasoningSetting>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelCatalog {
    /// Configured ways to reach a model server. [`crate::providers::resolve`] needs one to dial.
    ///
    /// An empty list is the pre-registry installation: settings that predate this field keep
    /// working, and a catalogue that *does* declare connections must resolve every model against
    /// one. Use [`ModelCatalog::with_legacy_connection`] to migrate.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<ProviderConnection>,
    pub models: Vec<ModelProfile>,
    pub quotas: Vec<TokenQuota>,
    pub routes: Vec<RoutingPreference>,
}

/// One declared shared-capacity group, and whether its models book against one durable quota.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedQuotaGroup {
    /// The owner's own name for the group.
    pub group: String,
    /// The connections in it, in catalogue order.
    pub connections: Vec<String>,
    /// Every model the group offers, with the quotas it books against.
    pub models: Vec<SharedQuotaModel>,
    /// True when every model in the group books against the same single quota.
    ///
    /// False means the group's usage would be accounted separately per model while the *provider*
    /// counts it once: the same spend would appear twice in this application's own figures.
    pub books_together: bool,
}

/// One model inside a shared-capacity group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedQuotaModel {
    pub model_id: String,
    pub connection_id: String,
    pub quota_ids: Vec<String>,
}

/// One independent validation finding in a model catalogue.
///
/// `validate` keeps returning the first error for existing callers; `validate_findings`
/// enumerates every finding with a stable subject so a configuration change can compare the
/// baseline with the candidate and refuse only findings the change would newly introduce.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CatalogFinding {
    /// Stable machine code (`connection.bad_url`, `model.unknown_connection`, …).
    pub code: String,
    /// Stable subject (connection/quota/model id or route task).
    pub subject: String,
    /// Human-readable detail safe to show: no URL credentials or query string.
    pub detail: String,
}

impl CatalogFinding {
    pub fn new(
        code: impl Into<String>,
        subject: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        CatalogFinding {
            code: code.into(),
            subject: subject.into(),
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogError {
    MissingIdentity,
    DuplicateModel,
    DuplicateQuota,
    DuplicateRoute,
    InvalidPrice,
    InvalidContext,
    InvalidQuota,
    UnknownQuota,
    UnknownModel,
    DuplicateReference,
    /// Two connections share an id.
    DuplicateConnection,
    /// A connection id is missing or padded with whitespace.
    InvalidConnection(String),
    /// A model names a connection the registry does not hold.
    UnknownConnection,
}

impl ModelCatalog {
    /// Retire the capacity from the old provider listing when a connection is rebound.
    ///
    /// A rebound connection names a different endpoint or account, so a listing and a capability
    /// check gathered against the previous one describe a different peer. Both are dropped; the
    /// owner's own settings are not touched.
    pub fn retire_listed_context(&mut self, connection_id: &str) {
        for model in &mut self.models {
            if model.connection_id == connection_id {
                if let Some(observed) = &mut model.observed {
                    observed.context_tokens = None;
                }
                model.probed = None;
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.connections.is_empty()
            && self.models.is_empty()
            && self.quotas.is_empty()
            && self.routes.is_empty()
    }

    /// A catalogue that starts from the installation's single legacy provider.
    ///
    /// Enabling the registry must not lose the one server the owner already uses, so the legacy
    /// `provider_kind`/`provider_url` pair becomes a connection named `default`. A kind with no
    /// adapter is refused instead of being recorded as something the runtime cannot dial.
    pub fn with_legacy_connection(
        kind: &str,
        base_url: &str,
    ) -> Result<ModelCatalog, CatalogError> {
        let kind = ProviderKind::parse(kind).ok_or(CatalogError::InvalidConnection(kind.into()))?;
        let url = if base_url.trim().is_empty() {
            "http://127.0.0.1:11434".to_string()
        } else {
            base_url.trim().to_string()
        };
        let connection = ProviderConnection {
            id: "default".into(),
            kind,
            base_url: url,
            ..ProviderConnection::default()
        };
        connection
            .validate()
            .map_err(|error| CatalogError::InvalidConnection(error.to_string()))?;
        Ok(ModelCatalog {
            connections: vec![connection],
            ..ModelCatalog::default()
        })
    }

    /// Validate before any future use by a dispatcher. Does not imply authorization.
    /// Connections that are declared to share one capacity group, with what each of their models
    /// draws on.
    ///
    /// This is the accounting question the separation of identity asks: two connections that share an
    /// allowance must book against the *same* durable quota, or the same tokens are counted twice and
    /// the group looks twice as generous as it is. The function reports the group and the models that
    /// would book separately; it changes nothing, because which quota a model draws on is the owner's
    /// configuration and not something this build may quietly rewrite.
    pub fn shared_quota_groups(&self) -> Vec<SharedQuotaGroup> {
        let mut groups: std::collections::BTreeMap<String, Vec<&ProviderConnection>> =
            std::collections::BTreeMap::new();
        for connection in &self.connections {
            if let Some(group) = connection
                .quota_group
                .as_deref()
                .filter(|group| !group.trim().is_empty())
            {
                groups
                    .entry(group.to_string())
                    .or_default()
                    .push(connection);
            }
        }
        groups
            .into_iter()
            .filter(|(_, connections)| connections.len() > 1)
            .map(|(group, connections)| {
                let mut models: Vec<SharedQuotaModel> = Vec::new();
                for connection in &connections {
                    for model in self
                        .models
                        .iter()
                        .filter(|model| model.connection_id == connection.id)
                    {
                        models.push(SharedQuotaModel {
                            model_id: model.id.clone(),
                            connection_id: connection.id.clone(),
                            quota_ids: model.quota_ids.clone(),
                        });
                    }
                }
                let booked: std::collections::BTreeSet<String> = models
                    .iter()
                    .flat_map(|model| model.quota_ids.iter().cloned())
                    .collect();
                SharedQuotaGroup {
                    group,
                    connections: connections
                        .iter()
                        .map(|connection| connection.id.clone())
                        .collect(),
                    models,
                    books_together: booked.len() <= 1,
                }
            })
            .collect()
    }

    pub fn validate(&self) -> Result<(), CatalogError> {
        let mut connections = BTreeSet::new();
        for connection in &self.connections {
            if connection.id.trim().is_empty() || connection.id.trim() != connection.id {
                return Err(CatalogError::InvalidConnection(connection.id.clone()));
            }
            connection
                .validate()
                .map_err(|error| CatalogError::InvalidConnection(error.to_string()))?;
            if !connections.insert(connection.id.as_str()) {
                return Err(CatalogError::DuplicateConnection);
            }
        }
        let registry = !self.connections.is_empty();
        let mut quotas = BTreeSet::new();
        for quota in &self.quotas {
            if quota.id.trim().is_empty() {
                return Err(CatalogError::MissingIdentity);
            }
            if quota.tokens == 0 {
                return Err(CatalogError::InvalidQuota);
            }
            if !quotas.insert(quota.id.as_str()) {
                return Err(CatalogError::DuplicateQuota);
            }
        }
        let mut models = BTreeSet::new();
        let mut bindings = BTreeSet::new();
        for model in &self.models {
            if [
                model.id.as_str(),
                model.connection_id.as_str(),
                model.model_id.as_str(),
            ]
            .iter()
            .any(|id| id.trim().is_empty())
            {
                return Err(CatalogError::MissingIdentity);
            }
            if !models.insert(model.id.as_str())
                || !bindings.insert((model.connection_id.as_str(), model.model_id.as_str()))
            {
                return Err(CatalogError::DuplicateModel);
            }
            // Compatibility: an installation that has not migrated yet declares no connections,
            // and its single legacy provider still answers. Once a registry exists, a dangling
            // reference is a configuration error rather than something to discover at dispatch.
            if registry && !connections.contains(model.connection_id.as_str()) {
                return Err(CatalogError::UnknownConnection);
            }
            // A price class outside 0..=5 is not a statement anyone can act on. Class 0 used to mean
            // "local and free" and was rejected for a model the owner had not marked local; locality is
            // derived from evidence now, so a zero class on a private-network provider is a legitimate
            // free model rather than a contradiction. Relaxing this only accepts configurations the old
            // rule refused; it never accepts a value that used to be valid and is now wrong.
            if model.price_class.is_some_and(|price| price > 5) {
                return Err(CatalogError::InvalidPrice);
            }
            if model.peak_prices.as_ref().is_some_and(|peak| {
                peak.start_minute_utc >= 1440
                    || peak.end_minute_utc > 1440
                    || peak.start_minute_utc == peak.end_minute_utc
            }) || model
                .credit
                .as_ref()
                .is_some_and(|credit| credit.observed_at >= credit.valid_until)
            {
                return Err(CatalogError::InvalidPrice);
            }
            if model.context_tokens == Some(0)
                || model.provider_context_tokens == Some(0)
                || model.max_output_tokens == Some(0)
                || model.probed.as_ref().is_some_and(|probed| {
                    probed.probed_at <= 0
                        || probed.architecture_context == Some(0)
                        || probed.effective_context == Some(0)
                        || probed.max_generated == Some(0)
                })
                // A new listing may lower the provider limit. Keep the saved maxima so
                // admission can apply the new facts without making rediscovery unsaveable.
                || model.context_tokens
                    .into_iter()
                    .chain(model.provider_context_tokens)
                    .min()
                    .zip(model.max_output_tokens)
                    .is_some_and(|(context, output)| output > context)
            {
                return Err(CatalogError::InvalidContext);
            }
            let mut seen = BTreeSet::new();
            for id in &model.quota_ids {
                if !quotas.contains(id.as_str()) {
                    return Err(CatalogError::UnknownQuota);
                }
                if !seen.insert(id.as_str()) {
                    return Err(CatalogError::DuplicateReference);
                }
            }
        }
        let mut tasks = BTreeSet::new();
        for route in &self.routes {
            if route.task.trim().is_empty() {
                return Err(CatalogError::MissingIdentity);
            }
            if !tasks.insert(route.task.as_str()) {
                return Err(CatalogError::DuplicateRoute);
            }
            let mut seen = BTreeSet::new();
            for id in &route.model_ids {
                if !models.contains(id.as_str()) {
                    return Err(CatalogError::UnknownModel);
                }
                if !seen.insert(id.as_str()) {
                    return Err(CatalogError::DuplicateReference);
                }
            }
        }
        Ok(())
    }

    /// Enumerate every validation finding independently instead of stopping at the first error.
    ///
    /// Findings carry stable codes, subjects and URL-safe details so a candidate configuration
    /// can be compared with its baseline: a repair may remove or leave existing findings but
    /// must never add a new one (including a changed pre-existing finding). The order is
    /// deterministic.
    pub fn validate_findings(&self) -> Vec<CatalogFinding> {
        use crate::providers::ConnectionError;
        let mut findings = Vec::new();
        let mut connections = BTreeSet::new();
        for connection in &self.connections {
            let subject = connection.id.clone();
            if connection.id.trim().is_empty() || connection.id.trim() != connection.id {
                findings.push(CatalogFinding::new(
                    "connection.invalid_id",
                    subject.clone(),
                    "a connection needs an unpadded, non-empty id",
                ));
            }
            if let Err(error) = connection.validate() {
                let (code, detail) = match error {
                    ConnectionError::NoId => {
                        ("connection.invalid", "the connection has no id".to_string())
                    }
                    ConnectionError::PaddedId(id) => (
                        "connection.invalid",
                        format!("the connection id “{id}” has surrounding whitespace"),
                    ),
                    ConnectionError::NoUrl(id) => (
                        "connection.invalid",
                        format!("the connection “{id}” has no base URL"),
                    ),
                    ConnectionError::BadUrl { why, .. } => (
                        "connection.bad_url",
                        format!("the base URL cannot be used: {why}"),
                    ),
                    ConnectionError::QuotaGroupMalformed(id) => (
                        "connection.invalid",
                        format!(
                            "the shared-capacity group of “{id}” is empty or has surrounding whitespace"
                        ),
                    ),
                };
                findings.push(CatalogFinding::new(code, subject.clone(), detail));
            }
            if !connections.insert(connection.id.as_str()) {
                findings.push(CatalogFinding::new(
                    "connection.duplicate_id",
                    subject.clone(),
                    format!("another connection already uses the id “{subject}”"),
                ));
            }
        }
        let registry = !self.connections.is_empty();
        let mut quotas = BTreeSet::new();
        for quota in &self.quotas {
            if quota.id.trim().is_empty() {
                findings.push(CatalogFinding::new(
                    "quota.missing_id",
                    quota.id.clone(),
                    "a quota needs a non-empty id",
                ));
            } else if quota.tokens == 0 {
                findings.push(CatalogFinding::new(
                    "quota.invalid",
                    quota.id.clone(),
                    "a quota must allow at least one token",
                ));
            }
            if !quota.id.trim().is_empty() && !quotas.insert(quota.id.as_str()) {
                findings.push(CatalogFinding::new(
                    "quota.duplicate_id",
                    quota.id.clone(),
                    format!("another quota already uses the id “{}”", quota.id),
                ));
            }
        }
        let mut models = BTreeSet::new();
        let mut bindings = BTreeSet::new();
        for model in &self.models {
            let subject = if model.id.trim().is_empty() {
                format!("{}:{}", model.connection_id, model.model_id)
            } else {
                model.id.clone()
            };
            let empty_fields: Vec<&str> = [
                ("id", model.id.as_str()),
                ("connection_id", model.connection_id.as_str()),
                ("model_id", model.model_id.as_str()),
            ]
            .into_iter()
            .filter(|(_, value)| value.trim().is_empty())
            .map(|(name, _)| name)
            .collect();
            if !empty_fields.is_empty() {
                findings.push(CatalogFinding::new(
                    "model.missing_identity",
                    subject.clone(),
                    format!("a model needs {}", empty_fields.join(", ")),
                ));
            }
            if !model.id.trim().is_empty() {
                let duplicate_id = !models.insert(model.id.as_str());
                let duplicate_binding =
                    !bindings.insert((model.connection_id.as_str(), model.model_id.as_str()));
                if duplicate_id {
                    findings.push(CatalogFinding::new(
                        "model.duplicate_id",
                        model.id.clone(),
                        format!("another model already uses the id “{}”", model.id),
                    ));
                } else if duplicate_binding {
                    findings.push(CatalogFinding::new(
                        "model.duplicate_binding",
                        model.id.clone(),
                        format!(
                            "another model already binds connection “{}” to model “{}”",
                            model.connection_id, model.model_id
                        ),
                    ));
                }
            }
            if registry && !connections.contains(model.connection_id.as_str()) {
                findings.push(CatalogFinding::new(
                    "model.unknown_connection",
                    subject.clone(),
                    format!(
                        "the model names connection “{}”, which is not configured",
                        model.connection_id
                    ),
                ));
            }
            if model.price_class.is_some_and(|price| price > 5) {
                findings.push(CatalogFinding::new(
                    "model.invalid_price",
                    subject.clone(),
                    "a price class must be between 0 and 5",
                ));
            }
            if model.peak_prices.as_ref().is_some_and(|peak| {
                peak.start_minute_utc >= 1440
                    || peak.end_minute_utc > 1440
                    || peak.start_minute_utc == peak.end_minute_utc
            }) || model
                .credit
                .as_ref()
                .is_some_and(|credit| credit.observed_at >= credit.valid_until)
            {
                findings.push(CatalogFinding::new(
                    "model.invalid_price",
                    subject.clone(),
                    "a price period or credit validity window is invalid",
                ));
            }
            if model.context_tokens == Some(0)
                || model.provider_context_tokens == Some(0)
                || model.max_output_tokens == Some(0)
                || model.probed.as_ref().is_some_and(|probed| {
                    probed.probed_at <= 0
                        || probed.architecture_context == Some(0)
                        || probed.effective_context == Some(0)
                        || probed.max_generated == Some(0)
                })
                || model
                    .context_tokens
                    .into_iter()
                    .chain(model.provider_context_tokens)
                    .min()
                    .zip(model.max_output_tokens)
                    .is_some_and(|(context, output)| output > context)
            {
                findings.push(CatalogFinding::new(
                    "model.invalid_context",
                    subject.clone(),
                    "a context or output limit is zero or larger than the context",
                ));
            }
            let mut seen = BTreeSet::new();
            for id in &model.quota_ids {
                if !quotas.contains(id.as_str()) {
                    findings.push(CatalogFinding::new(
                        "model.unknown_quota",
                        subject.clone(),
                        format!("the model names quota “{id}”, which is not configured"),
                    ));
                }
                if !seen.insert(id.as_str()) {
                    findings.push(CatalogFinding::new(
                        "model.duplicate_quota_reference",
                        subject.clone(),
                        format!("the model names quota “{id}” more than once"),
                    ));
                }
            }
        }
        let mut tasks = BTreeSet::new();
        for route in &self.routes {
            let subject = route.task.clone();
            if route.task.trim().is_empty() {
                findings.push(CatalogFinding::new(
                    "route.missing_identity",
                    subject.clone(),
                    "a route needs a non-empty task name",
                ));
            } else if !tasks.insert(route.task.as_str()) {
                findings.push(CatalogFinding::new(
                    "route.duplicate_task",
                    subject.clone(),
                    format!("another route already uses the task “{}”", route.task),
                ));
            }
            let mut seen = BTreeSet::new();
            for id in &route.model_ids {
                if !models.contains(id.as_str()) {
                    findings.push(CatalogFinding::new(
                        "route.unknown_model",
                        subject.clone(),
                        format!("the route names model “{id}”, which is not in the catalogue"),
                    ));
                }
                if !seen.insert(id.as_str()) {
                    findings.push(CatalogFinding::new(
                        "route.duplicate_model_reference",
                        subject.clone(),
                        format!("the route names model “{id}” more than once"),
                    ));
                }
            }
        }
        findings.sort();
        findings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_capacity_group_reports_whether_its_models_book_together() {
        // The accounting question the identity separation asks: a group whose models book against
        // different quotas would count one provider allowance twice in this application's figures.
        use crate::providers::ProviderConnection;
        let connection = |id: &str, group: &str| ProviderConnection {
            id: id.into(),
            kind: crate::providers::ProviderKind::DeepSeek,
            base_url: "https://api.deepseek.com".into(),
            quota_group: Some(group.into()),
            ..ProviderConnection::default()
        };
        let model = |id: &str, connection: &str, quota: &str| ModelProfile {
            id: id.into(),
            connection_id: connection.into(),
            model_id: id.into(),
            enabled: true,
            quota_ids: vec![quota.into()],
            ..ModelProfile::default()
        };
        let catalogue = ModelCatalog {
            connections: vec![
                connection("a", "team"),
                connection("b", "team"),
                connection("c", "own"),
            ],
            models: vec![
                model("one", "a", "pool"),
                model("two", "b", "pool"),
                model("three", "c", "other"),
            ],
            ..ModelCatalog::default()
        };
        let groups = catalogue.shared_quota_groups();
        assert_eq!(groups.len(), 1, "a one-member group is not a shared group");
        let group = &groups[0];
        assert_eq!(group.group, "team");
        assert_eq!(group.connections, vec!["a".to_string(), "b".to_string()]);
        assert!(group.books_together, "both models book against one quota");
        // Two different quotas inside one group is the state that duplicates accounting.
        let mut split = catalogue.clone();
        split.models[1].quota_ids = vec!["second".into()];
        let groups = split.shared_quota_groups();
        assert!(!groups[0].books_together);
        assert_eq!(groups[0].models.len(), 2);
    }

    fn fixture() -> ModelCatalog {
        ModelCatalog {
            connections: Vec::new(),
            quotas: vec![TokenQuota {
                id: "shared-hour".into(),
                tokens: 20_000,
                period: QuotaPeriod::Hour,
                window: QuotaWindow::Rolling,
            }],
            models: vec![
                ModelProfile {
                    id: "local".into(),
                    connection_id: "ollama".into(),
                    model_id: "example".into(),
                    enabled: true,
                    local: true,
                    price_class: Some(0),
                    context_tokens: Some(8192),
                    capabilities: [Capability::Text, Capability::Coding].into_iter().collect(),
                    ..Default::default()
                },
                ModelProfile {
                    id: "remote".into(),
                    connection_id: "account".into(),
                    model_id: "example".into(),
                    enabled: true,
                    price_class: Some(1),
                    quota_ids: vec!["shared-hour".into()],
                    ..Default::default()
                },
                ModelProfile {
                    id: "remote-2".into(),
                    connection_id: "account".into(),
                    model_id: "other".into(),
                    enabled: true,
                    price_class: Some(2),
                    quota_ids: vec!["shared-hour".into()],
                    ..Default::default()
                },
            ],
            routes: vec![RoutingPreference {
                task: "coding".into(),
                model_ids: vec!["local".into(), "remote".into()],
                on_exhausted: ExhaustedAction::Wait,
                ..Default::default()
            }],
        }
    }

    #[test]
    fn a_listed_model_window_drives_auto_and_bounds_a_saved_override() {
        let mut model: ModelProfile =
            toml::from_str("[observed]\nobserved_at = 3600\ncontext_tokens = 1048576\n").unwrap();
        assert_eq!(model.effective_context_tokens(), Some(1_048_576));
        model.context_tokens = Some(524_288);
        let saved = toml::to_string(&model).unwrap();
        let mut reloaded: ModelProfile = toml::from_str(&saved).unwrap();
        assert_eq!(reloaded.effective_context_tokens(), Some(524_288));
        reloaded.context_tokens = Some(2_097_152);
        assert_eq!(reloaded.effective_context_tokens(), Some(1_048_576));
        assert_eq!(reloaded.context_tokens, Some(2_097_152));
    }

    #[test]
    fn catalogue_round_trips_in_settings_and_accepts_shared_quotas() {
        let mut settings = crate::config::Settings::default();
        settings.agent.model_catalog = fixture();
        settings.agent.model_catalog.models[0].equivalence_group = Some("verified-example".into());
        settings.agent.model_catalog.models[1].equivalence_group = Some("verified-example".into());
        settings.agent.model_catalog.routes[0].prefer_equivalent = true;
        settings.agent.model_catalog.routes[0].fallback_token_budget = Some(20_000);
        settings.agent.model_catalog.routes[0].return_to_primary = true;
        assert_eq!(settings.agent.model_catalog.validate(), Ok(()));
        let encoded = settings.to_toml().unwrap();
        let decoded = crate::config::Settings::from_toml(&encoded).unwrap();
        assert_eq!(decoded.agent.model_catalog, settings.agent.model_catalog);
    }

    #[test]
    fn legacy_settings_remain_local_without_enabling_new_routes() {
        let settings = crate::config::Settings::from_toml("[agent]\nmodel = \"legacy\"\n").unwrap();
        assert!(settings.agent.model_catalog.is_empty());
        assert_eq!(settings.agent.provider_url, "http://127.0.0.1:11434");
        assert_eq!(settings.agent.model, "legacy");
    }

    #[test]
    fn invalid_catalogue_references_and_limits_are_refused() {
        let mut catalog = fixture();
        // Class 0 is no longer tied to a manual locality flag: locality is derived, so a free model on a
        // private-network provider is a legitimate configuration rather than a contradiction.
        catalog.models[1].price_class = Some(0);
        assert_eq!(catalog.validate(), Ok(()));
        catalog.models[1].price_class = Some(6);
        assert_eq!(catalog.validate(), Err(CatalogError::InvalidPrice));
        catalog.models[1].price_class = None;
        catalog.models[1].context_tokens = Some(128);
        catalog.models[1].max_output_tokens = Some(256);
        assert_eq!(catalog.validate(), Err(CatalogError::InvalidContext));
        catalog.models[1].max_output_tokens = None;
        catalog.models[1].quota_ids.push("missing".into());
        assert_eq!(catalog.validate(), Err(CatalogError::UnknownQuota));
        catalog.models[1].quota_ids.pop();
        catalog.routes[0].model_ids.push("missing".into());
        assert_eq!(catalog.validate(), Err(CatalogError::UnknownModel));
        catalog.routes[0].model_ids.pop();
        catalog.routes[0].model_ids.push("local".into());
        assert_eq!(catalog.validate(), Err(CatalogError::DuplicateReference));
    }

    #[test]
    fn a_registered_connection_is_required_once_the_registry_exists() {
        let mut catalog = fixture();
        // Before migration there is no registry and the legacy single provider still answers.
        assert_eq!(catalog.validate(), Ok(()));
        catalog.connections = vec![crate::providers::ProviderConnection::new(
            "ollama",
            "http://127.0.0.1:11434",
        )];
        // The fixture's `account` connection is not registered, so the dangling reference is an
        // error rather than a surprise at dispatch time.
        assert_eq!(catalog.validate(), Err(CatalogError::UnknownConnection));
        catalog
            .connections
            .push(crate::providers::ProviderConnection::new(
                "account",
                "http://models.example.com:11434",
            ));
        assert_eq!(catalog.validate(), Ok(()));
        // Two connections may not share an id, because ids key quotas, wallet entries and receipts.
        let duplicate = catalog.connections[0].clone();
        catalog.connections.push(duplicate);
        assert_eq!(catalog.validate(), Err(CatalogError::DuplicateConnection));
        catalog.connections.pop();
        // An unusable base URL is refused at validation time, not at connect time.
        // `https` is now a transported scheme, so it validates; the refusal is about a
        // scheme the shared transport cannot dial at all.
        catalog.connections[1].base_url = "https://models.example.com".into();
        assert_eq!(catalog.validate(), Ok(()));
        catalog.connections[1].base_url = "ftp://models.example.com".into();
        assert!(matches!(
            catalog.validate(),
            Err(CatalogError::InvalidConnection(_))
        ));
    }

    #[test]
    fn the_legacy_provider_pair_migrates_into_one_connection() {
        let catalog = ModelCatalog::with_legacy_connection(" Ollama ", "").unwrap();
        assert_eq!(catalog.connections.len(), 1);
        assert_eq!(catalog.connections[0].id, "default");
        assert_eq!(catalog.connections[0].base_url, "http://127.0.0.1:11434");
        assert!(catalog.connections[0].enabled);
        assert_eq!(catalog.validate(), Ok(()));
        // A kind with no adapter is refused, and nothing is invented in its place.
        let mut unknown = ModelCatalog::with_legacy_connection("unknown-provider", "http://x");
        assert!(matches!(
            unknown,
            Err(CatalogError::InvalidConnection(kind)) if kind == "unknown-provider"
        ));
        unknown = ModelCatalog::with_legacy_connection("ollama", "http://user:secret@host");
        assert!(matches!(unknown, Err(CatalogError::InvalidConnection(_))));
    }

    #[test]
    fn connections_and_discovery_evidence_survive_the_settings_file() {
        let mut settings = crate::config::Settings::default();
        settings.agent.model_catalog = ModelCatalog {
            connections: vec![crate::providers::ProviderConnection {
                id: "default".into(),
                kind: crate::providers::ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                account: Some("home".into()),
                ..crate::providers::ProviderConnection::default()
            }],
            models: vec![ModelProfile {
                id: "default:tiny:1b".into(),
                connection_id: "default".into(),
                model_id: "tiny:1b".into(),
                enabled: true,
                local: true,
                price_class: Some(0),
                capabilities: [Capability::Text].into_iter().collect(),
                observed: Some(ObservedMetadata {
                    observed_at: 1_795_780_800,
                    capabilities: [Capability::Text, Capability::ToolCalling]
                        .into_iter()
                        .collect(),
                    unmapped: ["sparkle-mode".to_string()].into_iter().collect(),
                    parameters: Some("1B".into()),
                    size_bytes: Some(900 * 1024 * 1024),
                    digest: None,
                    context_tokens: None,
                }),
                probed: Some(ProbedCapacity {
                    architecture_context: Some(32_768),
                    effective_context: Some(8_192),
                    max_generated: Some(2_048),
                    probed_at: 1_795_780_900,
                }),
                ..ModelProfile::default()
            }],
            ..ModelCatalog::default()
        };
        assert_eq!(settings.agent.model_catalog.validate(), Ok(()));
        let encoded = settings.to_toml().unwrap();
        let decoded = crate::config::Settings::from_toml(&encoded).unwrap();
        assert_eq!(decoded.agent.model_catalog, settings.agent.model_catalog);
        // An installation with nothing configured writes no catalogue block at all.
        let plain = crate::config::Settings::default();
        assert!(!plain.to_toml().unwrap().contains("model_catalog"));
    }

    #[test]
    fn a_capability_check_record_needs_a_date_and_nonzero_facts() {
        // A probe is evidence with a date. An all-unknown answer is still evidence that the check
        // ran; a zero fact or a record with no date is not.
        let mut catalog = fixture();
        catalog.connections = vec![
            crate::providers::ProviderConnection::new("ollama", "http://127.0.0.1:11434"),
            crate::providers::ProviderConnection::new("account", "http://models.example.com:11434"),
        ];
        assert_eq!(catalog.validate(), Ok(()));
        catalog.models[0].probed = Some(ProbedCapacity {
            probed_at: 1,
            ..ProbedCapacity::default()
        });
        assert_eq!(catalog.validate(), Ok(()));
        for broken in [
            ProbedCapacity {
                probed_at: 0,
                ..ProbedCapacity::default()
            },
            ProbedCapacity {
                probed_at: 1,
                architecture_context: Some(0),
                ..ProbedCapacity::default()
            },
            ProbedCapacity {
                probed_at: 1,
                effective_context: Some(0),
                ..ProbedCapacity::default()
            },
            ProbedCapacity {
                probed_at: 1,
                max_generated: Some(0),
                ..ProbedCapacity::default()
            },
        ] {
            catalog.models[0].probed = Some(broken);
            assert_eq!(catalog.validate(), Err(CatalogError::InvalidContext));
        }
    }

    #[test]
    fn a_rebound_connection_retires_its_listing_and_probe() {
        // The record describes the peer and artifact it was measured against. A rebound connection
        // is a different peer, so the listing and the check go; the owner's own settings stay.
        let mut catalog = fixture();
        catalog.models[0].observed = Some(ObservedMetadata {
            context_tokens: NonZeroU64::new(8_192),
            ..ObservedMetadata::default()
        });
        catalog.models[0].probed = Some(ProbedCapacity {
            architecture_context: Some(32_768),
            probed_at: 1,
            ..ProbedCapacity::default()
        });
        catalog.models[1].probed = Some(ProbedCapacity {
            architecture_context: Some(16_384),
            probed_at: 1,
            ..ProbedCapacity::default()
        });
        catalog.retire_listed_context("ollama");
        assert_eq!(
            catalog.models[0]
                .observed
                .as_ref()
                .and_then(|observed| observed.context_tokens),
            None
        );
        assert!(catalog.models[0].probed.is_none());
        assert!(
            catalog.models[1].probed.is_some(),
            "another connection's measurement is not this connection's to drop"
        );
    }

    #[test]
    fn duplicate_bindings_and_zero_quota_are_refused() {
        let mut catalog = fixture();
        catalog.quotas[0].tokens = 0;
        assert_eq!(catalog.validate(), Err(CatalogError::InvalidQuota));
        catalog.quotas[0].tokens = 100;
        let mut duplicate = catalog.models[0].clone();
        duplicate.id = "different-id".into();
        catalog.models.push(duplicate);
        assert_eq!(catalog.validate(), Err(CatalogError::DuplicateModel));
    }
    #[test]
    fn a_probed_effective_window_counts_but_architecture_ceiling_alone_stays_unknown() {
        let mut model = ModelProfile {
            id: "local-small".into(),
            connection_id: "local".into(),
            model_id: "tiny:1b".into(),
            enabled: true,
            local: true,
            ..ModelProfile::default()
        };
        assert_eq!(model.effective_context_tokens(), None);
        // Only the architecture maximum was reported: never claim it as the effective window.
        model.probed = Some(ProbedCapacity {
            architecture_context: Some(131_072),
            effective_context: None,
            max_generated: Some(4_096),
            probed_at: 100,
        });
        assert_eq!(model.reported_context_tokens(), None);
        assert_eq!(model.effective_context_tokens(), None);
        // The runtime-reported effective window (local Ollama /api/ps) becomes usable evidence.
        model.probed = Some(ProbedCapacity {
            architecture_context: Some(131_072),
            effective_context: Some(4_096),
            max_generated: Some(4_096),
            probed_at: 101,
        });
        assert_eq!(model.reported_context_tokens(), Some(4_096));
        assert_eq!(model.effective_context_tokens(), Some(4_096));
        // An owner-configured smaller window still wins; a larger configured value is bounded.
        model.context_tokens = Some(2_048);
        assert_eq!(model.effective_context_tokens(), Some(2_048));
        model.context_tokens = Some(32_768);
        assert_eq!(model.effective_context_tokens(), Some(4_096));
        // A narrower listed provider window wins over a stale wider probe.
        model.observed = Some(ObservedMetadata {
            context_tokens: Some(std::num::NonZeroU64::new(2_048).unwrap()),
            ..ObservedMetadata::default()
        });
        assert_eq!(model.effective_context_tokens(), Some(2_048));
    }
}
