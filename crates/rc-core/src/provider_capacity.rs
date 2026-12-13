//! Structured capacity evidence for an executor safe point (Phase 25.11.1).
//!
//! Two levels live here, and the difference is the whole point of the module:
//!
//! * [`Snapshot`] is the one reading the executor's threshold is allowed to act on. It is
//!   deliberately narrow, so a safe point cannot be triggered by anything a provider did not
//!   actually report: either a provider-stated percentage, a token allowance the local ledger
//!   really holds, or the provider stating outright that no ordinary usage is left.
//! * [`Report`] is the provider-neutral record of everything one read-only adapter observed: the
//!   windows with their durations and resets, the credit balance in the provider's own unit, the
//!   exhaustion verdict, whether the account is permitted ordinary usage, when the reading was
//!   taken and when it becomes stale.
//!
//! Neither level can authorize anything. Capacity is a *reading*, and a reading that is missing,
//! unanswered or stale stays unknown: it is never filled in from a token count, and a percentage
//! is never turned into a token allowance or a currency amount.

use serde::{Deserialize, Serialize};

/// A provider-reported percentage or a known token allowance from the local ledger.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    reading: Reading,
    pub reset_at: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Reading {
    ReportedPercentage(u16),
    LedgerTokens {
        remaining: u64,
        limit: std::num::NonZeroU64,
    },
    /// The provider itself said ordinary usage is blocked, without stating a share.
    ///
    /// A credit balance of zero or a depleted workspace is a real, provider-reported fact even
    /// when no percentage accompanies it, so it must be able to reach a safe point. What it must
    /// *not* do is invent the share that was used: `remaining_basis_points()` stays `None`.
    ExhaustedWithoutShare,
}

impl Snapshot {
    /// The provider's remaining percentage in hundredths of a percent.
    pub fn new(remaining_basis_points: u16, reset_at: Option<i64>) -> Option<Self> {
        (remaining_basis_points <= 10_000).then_some(Self {
            reading: Reading::ReportedPercentage(remaining_basis_points),
            reset_at,
        })
    }

    /// The provider stated that no ordinary usage remains, without stating a share.
    pub fn exhausted(reset_at: Option<i64>) -> Self {
        Self {
            reading: Reading::ExhaustedWithoutShare,
            reset_at,
        }
    }

    pub(crate) fn from_ledger(remaining: u64, limit: u64, reset_at: Option<i64>) -> Option<Self> {
        Some(Self {
            reading: Reading::LedgerTokens {
                remaining,
                limit: std::num::NonZeroU64::new(limit)?,
            },
            reset_at,
        })
    }

    pub fn remaining_basis_points(self) -> Option<u16> {
        match self.reading {
            Reading::ReportedPercentage(value) => Some(value),
            Reading::LedgerTokens { .. } | Reading::ExhaustedWithoutShare => None,
        }
    }

    /// True when this reading can only mean "stop now".
    pub fn is_exhausted(self) -> bool {
        match self.reading {
            Reading::ReportedPercentage(value) => value == 0,
            Reading::LedgerTokens { remaining, .. } => remaining == 0,
            Reading::ExhaustedWithoutShare => true,
        }
    }
}

/// The owner chooses a threshold in percent. Zero still stops at exhaustion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct WarningThreshold(u8);

impl Default for WarningThreshold {
    fn default() -> Self {
        Self(10)
    }
}

impl TryFrom<u8> for WarningThreshold {
    type Error = &'static str;

    fn try_from(percent: u8) -> Result<Self, Self::Error> {
        (percent <= 100)
            .then_some(Self(percent))
            .ok_or("capacity warning must be between 0 and 100 percent")
    }
}

impl From<WarningThreshold> for u8 {
    fn from(threshold: WarningThreshold) -> Self {
        threshold.0
    }
}

impl WarningThreshold {
    pub fn reached(self, snapshot: Snapshot) -> bool {
        match snapshot.reading {
            Reading::ReportedPercentage(value) => value <= u16::from(self.0) * 100,
            Reading::LedgerTokens { remaining, limit } => {
                u128::from(remaining) * 100 <= u128::from(limit.get()) * u128::from(self.0)
            }
            // A provider that says ordinary usage is blocked has crossed every threshold,
            // including a threshold the owner set to zero.
            Reading::ExhaustedWithoutShare => true,
        }
    }
}

/// Why further work is paused, recorded in the existing workload journal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pause {
    pub provider: String,
    /// The provider's own reading, when it made one.
    ///
    /// A disappearing provider reports nothing, so this stays `None` rather than carrying a
    /// fabricated zero: "the process died" and "it said 0 percent is left" are different facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<Snapshot>,
    /// Why work stopped, as far as this application actually observed.
    ///
    /// A record written before this field existed was written by the executor's capacity
    /// threshold checkpoint — the only producer that existed then — so it deserializes as
    /// [`PauseKind::CapacityExhaustion`] rather than as unknown. See [`Pause::reason`].
    #[serde(default = "legacy_pause_reason")]
    pub reason: PauseReason,
}

/// The verified reason a workload is paused.
///
/// The categories are deliberately separate events in the owner's day, and the application must
/// not report one as another: a provider whose process died, a provider that is out of quota, a
/// dropped connection and a deliberate cancellation all leave the same durable *state* but demand
/// different next steps from the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseKind {
    /// The provider's reported capacity crossed the owner's threshold, including full exhaustion.
    /// Which of the two is in [`Pause::snapshot`], not implied by this variant.
    CapacityExhaustion,
    /// The provider did not answer a probe it answers normally.
    ProviderUnavailable,
    /// The transport between this application and the provider failed.
    NetworkInterruption,
    /// The provider's process ended.
    ProviderProcessEnded,
    /// The owner stopped the work; only the owner restarts it.
    OwnerCancelled,
    /// The application stopped at a safe point because it is shutting down.
    ApplicationShutdown,
    /// Something else was actually observed, and the observation is recorded.
    OtherVerified,
    /// Nothing established why work stopped.
    ///
    /// A reason this build does not recognise also lands here rather than failing the whole
    /// journal, because an unreadable reason must not cost the owner the recoverable record.
    #[serde(other)]
    Unknown,
}

impl PauseKind {
    /// Every kind, in reporting order.
    pub const ALL: [PauseKind; 8] = [
        PauseKind::CapacityExhaustion,
        PauseKind::ProviderUnavailable,
        PauseKind::NetworkInterruption,
        PauseKind::ProviderProcessEnded,
        PauseKind::OwnerCancelled,
        PauseKind::ApplicationShutdown,
        PauseKind::OtherVerified,
        PauseKind::Unknown,
    ];

    /// Stable identifier used by localisation and the durable journal.
    pub fn as_str(self) -> &'static str {
        match self {
            PauseKind::CapacityExhaustion => "capacity_exhaustion",
            PauseKind::ProviderUnavailable => "provider_unavailable",
            PauseKind::NetworkInterruption => "network_interruption",
            PauseKind::ProviderProcessEnded => "provider_process_ended",
            PauseKind::OwnerCancelled => "owner_cancelled",
            PauseKind::ApplicationShutdown => "application_shutdown",
            PauseKind::OtherVerified => "other_verified",
            PauseKind::Unknown => "unknown",
        }
    }

    /// Localisation key for a status surface. Never a provider name.
    pub fn label_key(self) -> &'static str {
        match self {
            PauseKind::CapacityExhaustion => "workload.pause.capacity_exhaustion",
            PauseKind::ProviderUnavailable => "workload.pause.provider_unavailable",
            PauseKind::NetworkInterruption => "workload.pause.network_interruption",
            PauseKind::ProviderProcessEnded => "workload.pause.provider_process_ended",
            PauseKind::OwnerCancelled => "workload.pause.owner_cancelled",
            PauseKind::ApplicationShutdown => "workload.pause.application_shutdown",
            PauseKind::OtherVerified => "workload.pause.other_verified",
            PauseKind::Unknown => "workload.pause.unknown",
        }
    }

    /// True when the provider, rather than a person, is why nothing is running.
    pub fn is_provider_side(self) -> bool {
        matches!(
            self,
            PauseKind::CapacityExhaustion
                | PauseKind::ProviderUnavailable
                | PauseKind::NetworkInterruption
                | PauseKind::ProviderProcessEnded
        )
    }

    /// True when continuing is the application's decision to offer, not the owner's to make first.
    ///
    /// A cancellation, an unverified reason and an unknown reason all keep the workload stopped
    /// until a person explicitly says to continue: silently restarting work somebody stopped, or
    /// work nobody can explain, is the failure this predicate prevents.
    pub fn continues_without_owner_decision(self) -> bool {
        matches!(
            self,
            PauseKind::CapacityExhaustion
                | PauseKind::ProviderUnavailable
                | PauseKind::NetworkInterruption
                | PauseKind::ProviderProcessEnded
                | PauseKind::ApplicationShutdown
        )
    }

    /// True when this kind is an observation rather than an inference.
    pub fn is_verified(self) -> bool {
        self != PauseKind::Unknown
    }
}

/// Why a workload is paused, plus the observation that established it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseReason {
    pub kind: PauseKind,
    /// A bounded, non-secret observation such as a transport error label. Never a credential and
    /// never a guess about the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Default for PauseReason {
    fn default() -> Self {
        Self::unknown()
    }
}

impl PauseReason {
    /// The provider reported its own capacity below the owner's threshold.
    pub fn capacity_exhaustion() -> Self {
        Self::bare(PauseKind::CapacityExhaustion)
    }

    /// The provider stopped answering.
    pub fn provider_unavailable(detail: impl Into<String>) -> Self {
        Self::observed(PauseKind::ProviderUnavailable, detail)
    }

    /// The transport to the provider failed.
    pub fn network_interruption(detail: impl Into<String>) -> Self {
        Self::observed(PauseKind::NetworkInterruption, detail)
    }

    /// The provider's process ended.
    pub fn provider_process_ended(detail: impl Into<String>) -> Self {
        Self::observed(PauseKind::ProviderProcessEnded, detail)
    }

    /// The owner cancelled the run.
    pub fn owner_cancelled() -> Self {
        Self::bare(PauseKind::OwnerCancelled)
    }

    /// The application is shutting down at a safe point.
    pub fn application_shutdown() -> Self {
        Self::bare(PauseKind::ApplicationShutdown)
    }

    /// Some other observation, recorded as it was made.
    pub fn other_verified(detail: impl Into<String>) -> Self {
        Self::observed(PauseKind::OtherVerified, detail)
    }

    /// Nothing established the reason.
    pub fn unknown() -> Self {
        Self::bare(PauseKind::Unknown)
    }

    fn bare(kind: PauseKind) -> Self {
        Self { kind, detail: None }
    }

    fn observed(kind: PauseKind, detail: impl Into<String>) -> Self {
        let detail = bounded_observation(detail.into());
        Self {
            kind,
            detail: (!detail.is_empty()).then_some(detail),
        }
    }

    /// The kind, for matching.
    pub fn kind(&self) -> PauseKind {
        self.kind
    }

    /// True when the reason is an observation rather than a default.
    pub fn is_verified(&self) -> bool {
        self.kind.is_verified()
    }
}

/// A transport detail is evidence, so it is kept short and stripped of control characters before
/// it can reach the journal or a status surface.
fn bounded_observation(detail: String) -> String {
    detail
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_OBSERVATION_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Long enough for a real transport label, short enough to stay evidence rather than a log.
const MAX_OBSERVATION_CHARS: usize = 160;

/// A pause recorded before [`Pause`] carried a reason was written by the executor's capacity
/// threshold checkpoint, because nothing else wrote that field.
fn legacy_pause_reason() -> PauseReason {
    PauseReason::capacity_exhaustion()
}

impl Pause {
    /// A pause caused by the provider's own capacity reading.
    pub fn on_capacity(provider: impl Into<String>, snapshot: Snapshot) -> Self {
        Self {
            provider: provider.into(),
            snapshot: Some(snapshot),
            reason: PauseReason::capacity_exhaustion(),
        }
    }

    /// A pause caused by something that was observed but produced no capacity reading.
    ///
    /// `snapshot` is `None` unless the provider really did report one, so a disappeared provider
    /// never appears to have told this application how much capacity it had left.
    pub fn on_disappearance(
        provider: impl Into<String>,
        reason: PauseReason,
        snapshot: Option<Snapshot>,
    ) -> Self {
        Self {
            provider: provider.into(),
            snapshot,
            reason,
        }
    }

    /// The verified kind.
    pub fn kind(&self) -> PauseKind {
        self.reason.kind
    }

    /// True when a person must decide before work continues.
    pub fn awaits_owner_decision(&self) -> bool {
        !self.reason.kind.continues_without_owner_decision()
    }
}

/// Whether the provider answered the read-only capacity probe at all.
///
/// A failed probe is **not** "available", and it is not exhaustion either: the two are different
/// facts and the owner is told which one happened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Availability {
    /// The provider answered a read-only status request.
    Answered,
    /// The probe did not produce an answer. `reason` is a bounded transport label, never a claim
    /// about the account.
    Unanswered { reason: String },
}

/// One quota window, exactly as the provider described it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    /// The provider's own name for this window, when it has one.
    pub label: Option<String>,
    /// Remaining share in hundredths of a percent. Derived as `100% - used` inside **one**
    /// provider window; it is never converted into tokens.
    pub remaining_basis_points: u16,
    /// How long the window lasts, when the provider states it.
    pub duration_minutes: Option<u32>,
    /// Unix seconds when this window resets, when the provider states it.
    pub resets_at: Option<i64>,
}

/// The provider-reported credit state, in the provider's own unit.
///
/// `balance` is kept as the provider's text. It is displayed as evidence and is never parsed into
/// tokens, converted into another currency or compared with a tariff this application invented.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credit {
    /// The provider's own statement that a credit balance is available.
    pub has_credits: bool,
    /// The provider's own statement that the balance is not metered.
    pub unlimited: bool,
    pub balance: Option<String>,
}

/// The provider's own statement that ordinary usage is blocked, and the kind it named.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExhaustionKind {
    RateLimit,
    CreditsDepleted,
    UsageLimit,
    /// The provider named a kind this build does not recognise; the name is kept verbatim.
    Unrecognised(String),
}

/// Exhaustion as reported, which is never inferred from a percentage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Exhaustion {
    /// The provider reported no exhaustion.
    NotReported,
    /// The provider says ordinary usage is blocked.
    Reached { kind: ExhaustionKind },
}

/// Everything one read-only adapter observed about one provider binding.
///
/// The fields mirror the Phase 25.11.1 contract one for one. A field the adapter could not read
/// stays absent; nothing is estimated to fill it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// What was asked, as the owner named it — a connection id, a catalogue model id or a
    /// provider label. It identifies the reading, not a permission.
    pub provider: String,
    pub availability: Availability,
    /// Every window the provider reported. A provider with one window reports one.
    pub windows: Vec<Window>,
    pub credit: Option<Credit>,
    pub exhaustion: Exhaustion,
    /// The provider's own permission for ordinary included usage, when it states one.
    ///
    /// `None` is "not stated". A false value means no ordinary usage is allowed *now*; the
    /// application must not infer recovery from a percentage or a reset time the provider also
    /// reported.
    pub ordinary_usage: Option<bool>,
    /// Unix seconds when this reading was taken.
    pub observed_at: i64,
    /// Unix seconds after which this reading must not drive a decision.
    pub stale_at: Option<i64>,
}

impl Report {
    /// A reading that produced no capacity fact.
    ///
    /// Used when a probe failed or no adapter applies, so the caller has a value that says
    /// "unknown" instead of a default that looks like "plenty left".
    pub fn unanswered(provider: impl Into<String>, reason: impl Into<String>, now: i64) -> Self {
        Report {
            provider: provider.into(),
            availability: Availability::Unanswered {
                reason: reason.into(),
            },
            windows: Vec::new(),
            credit: None,
            exhaustion: Exhaustion::NotReported,
            ordinary_usage: None,
            observed_at: now,
            stale_at: None,
        }
    }

    /// True when the provider actually answered.
    pub fn is_available(&self) -> bool {
        self.availability == Availability::Answered
    }

    /// True when this reading is too old to drive a decision.
    pub fn is_stale(&self, now: i64) -> bool {
        self.stale_at.is_some_and(|stale_at| now >= stale_at)
    }

    /// The window with the least remaining share, which governs the safe point.
    ///
    /// Ties keep the first reported window, so a provider that reports a short window before a
    /// long one still gets the short one's answer for equal percentages.
    pub fn strictest(&self) -> Option<&Window> {
        self.windows
            .iter()
            .min_by_key(|window| window.remaining_basis_points)
    }

    /// True when the provider says ordinary usage is blocked.
    ///
    /// This is the provider's verdict, not a derivation: a percentage of zero without that
    /// statement still reports exhaustion, and a percentage of 100% *used* without it does too,
    /// but neither invents a recovery the provider did not grant.
    pub fn is_exhausted(&self) -> bool {
        matches!(self.exhaustion, Exhaustion::Reached { .. })
            || self.ordinary_usage == Some(false)
            || self
                .strictest()
                .is_some_and(|window| window.remaining_basis_points == 0)
    }

    /// The reading the executor's threshold may act on, or `None` when nothing is known.
    ///
    /// Unknown, unanswered and stale all return `None`. A provider's own verdict that ordinary
    /// usage is blocked outranks any percentage it also reported: a share that is not zero is not
    /// permission to continue, and recovery is never inferred from a percentage or a reset time.
    pub fn snapshot(&self, now: i64) -> Option<Snapshot> {
        if !self.is_available() || self.is_stale(now) {
            return None;
        }
        let strictest = self.strictest();
        let stated = matches!(self.exhaustion, Exhaustion::Reached { .. })
            || self.ordinary_usage == Some(false);
        if stated {
            return Some(match strictest {
                Some(window) if window.remaining_basis_points == 0 => {
                    Snapshot::new(0, window.resets_at)?
                }
                other => Snapshot::exhausted(other.and_then(|window| window.resets_at)),
            });
        }
        strictest.and_then(|window| Snapshot::new(window.remaining_basis_points, window.resets_at))
    }
}

/// A provider's read-only capacity interface.
///
/// This is the generic extension contract: a new provider adds an adapter that implements it, and
/// nothing in the workload executor learns that provider's name. Implementations read only —
/// no recharge, no reset-credit redemption, no purchase and no inference request.
pub trait Reader {
    /// Read the current capacity. A probe that fails returns an unanswered [`Report`] rather than
    /// an error, so "I could not ask" and "the provider said no" stay distinguishable.
    fn read(&mut self, now: i64) -> Report;
}

/// Turn a provider percentage into the remaining share of one window.
///
/// The provider reports what it used; the share that is left is the remainder of the same window
/// and nothing else. Out-of-range input is refused rather than clamped, because a provider that
/// answered nonsense has not been understood.
pub fn remaining_basis_points(used_percent: u8) -> Option<u16> {
    (used_percent <= 100).then(|| u16::from(100 - used_percent) * 100)
}

/// Restrict a catalogue to the connections a paused workload could legitimately move to.
///
/// This is the *one* definition of "eligible replacement", shared by the handover that performs
/// the move and the review that only shows the owner what would happen. Two implementations would
/// eventually disagree, and the one the owner reads must be the one the code acts on.
///
/// A candidate is excluded when it is the same connection the workload just failed on, when it is
/// only a different spelling of that same endpoint under the same account, and when `permits` says
/// this exact destination is not authorized. `permits` is asked per exact candidate, so a grant for
/// one endpoint never authorizes another.
pub fn eligible_replacements(
    session: &crate::workload::Session<'_>,
    catalogue: &crate::model_catalog::ModelCatalog,
    mut permits: impl FnMut(
        &crate::providers::ProviderConnection,
        &crate::providers::ResolvedModel,
    ) -> bool,
) -> Option<crate::model_catalog::ModelCatalog> {
    let pause = session.workload().capacity_pause.as_ref()?;
    let previous = catalogue
        .models
        .iter()
        .find(|model| model.id == pause.provider)
        .and_then(|model| {
            catalogue
                .connections
                .iter()
                .find(|connection| connection.id == model.connection_id)
        })?;
    let previous_url = crate::providers::normalize_base_url(&previous.base_url).ok();
    let mut eligible = catalogue.clone();
    for model in &mut eligible.models {
        model.enabled = crate::providers::resolve(catalogue, &model.id).is_ok_and(|binding| {
            catalogue
                .connections
                .iter()
                .find(|connection| connection.id == binding.connection_id)
                .is_some_and(|connection| {
                    connection.id != previous.id
                        && (previous_url.as_ref() != Some(&binding.base_url)
                            || connection.kind != previous.kind
                            || connection.account != previous.account)
                        // A connection the owner told us shares one allowance with the exhausted one
                        // is not independent capacity, so a handover to it would only move the
                        // failure. It is excluded rather than offered as a fresh start.
                        && !shares_capacity_group(previous, connection)
                        && permits(connection, &binding)
                })
        });
    }
    Some(eligible)
}

/// True when two connections are *known* to draw on one shared-capacity group.
///
/// Only an explicitly configured group can establish this. Two connections without one have an
/// unknown relationship — which is why they are still offered, but reported as
/// [`Independence::Unknown`] instead of as an independent allowance.
pub fn shares_capacity_group(
    previous: &crate::providers::ProviderConnection,
    candidate: &crate::providers::ProviderConnection,
) -> bool {
    match (
        previous.quota_group.as_deref(),
        candidate.quota_group.as_deref(),
    ) {
        (Some(left), Some(right)) => !left.trim().is_empty() && left == right,
        _ => false,
    }
}

/// What is known about a candidate's independence from the exhausted group.
pub fn independence_of(
    previous: &crate::providers::ProviderConnection,
    candidate: &crate::providers::ProviderConnection,
) -> Independence {
    match (
        previous.quota_group.as_deref(),
        candidate.quota_group.as_deref(),
    ) {
        (Some(left), Some(right)) if !left.trim().is_empty() && !right.trim().is_empty() => {
            if left == right {
                Independence::Shared(left.to_string())
            } else {
                Independence::Confirmed
            }
        }
        // An account group says nothing about capacity, so it is reported instead of independence
        // rather than as evidence for it: one account may hold separate allowances.
        _ => match (
            previous.account_group.as_deref(),
            candidate.account_group.as_deref(),
        ) {
            (Some(left), Some(right))
                if !left.trim().is_empty() && !right.trim().is_empty() && left == right =>
            {
                Independence::SameAccount(left.to_string())
            }
            // At least one side states nothing, so no relationship is established either way.
            _ => Independence::Unknown,
        },
    }
}

/// Review which replacements the router would choose, without moving anything.
///
/// The paused workload, its confirmed progress and the journal are read and not written, so an
/// owner can look at what a handover would do before allowing it. The candidates come from the
/// same eligibility and routing code `resume_on_route` uses, in the order the router would take
/// them, so the review cannot promise a destination the handover would refuse.
pub fn review_replacements(
    session: &crate::workload::Session<'_>,
    catalogue: &crate::model_catalog::ModelCatalog,
    ledger: &crate::quota::QuotaLedger,
    requirement: &crate::routing::Workload,
    now: i64,
    permits: impl FnMut(&crate::providers::ProviderConnection, &crate::providers::ResolvedModel) -> bool,
) -> Vec<Replacement> {
    // The connection the work just failed on: every candidate's independence is reported relative to
    // the shared-capacity group *it* belongs to.
    let Some(previous) = session
        .workload()
        .capacity_pause
        .as_ref()
        .and_then(|pause| {
            catalogue
                .models
                .iter()
                .find(|model| model.id == pause.provider)
                .and_then(|model| {
                    catalogue
                        .connections
                        .iter()
                        .find(|connection| connection.id == model.connection_id)
                })
        })
        .cloned()
    else {
        return Vec::new();
    };
    let Some(eligible) = eligible_replacements(session, catalogue, permits) else {
        return Vec::new();
    };
    let mut ranked = Vec::new();
    // The router is asked for one candidate at a time, each time excluding those already taken, so
    // the ranking comes from the router itself rather than a second ordering invented here.
    let mut remaining = eligible.clone();
    while let Some(binding) = crate::routing::choose(&remaining, ledger, requirement, now)
        .model_id()
        .and_then(|id| crate::providers::resolve(&remaining, id).ok())
    {
        let connection = eligible
            .connections
            .iter()
            .find(|connection| connection.id == binding.connection_id);
        let account = connection.and_then(|connection| connection.account.clone());
        let independence = connection.map_or(Independence::Unknown, |connection| {
            independence_of(&previous, connection)
        });
        ranked.push(Replacement {
            connection_id: binding.connection_id.clone(),
            model_id: binding.model_id.clone(),
            provider_model: binding.provider_model.clone(),
            base_url: binding.base_url.clone(),
            kind: binding.kind,
            account,
            local: binding.local,
            shared_quotas: binding.quota_ids.clone(),
            independence,
        });
        for model in &mut remaining.models {
            if model.id == binding.model_id {
                model.enabled = false;
            }
        }
    }
    ranked
}

/// How a candidate's capacity relates to the one that just stopped serving this workload.
///
/// The three answers are deliberately different facts. A provider-reported or explicitly configured
/// relationship can establish that two destinations draw on *one* allowance, and an unknown
/// relationship cannot be reported as independence: that is the direction a status surface must never
/// guess in, because it would present capacity the owner does not have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Independence {
    /// Both connections state different shared-capacity groups, so their allowances are separate.
    Confirmed,
    /// Nothing establishes the relationship, so it is not presented as independent capacity.
    Unknown,
    /// The two connections are known to draw on one shared-capacity group.
    Shared(String),
    /// The two connections are known to bill to one account, without saying anything about capacity.
    ///
    /// This is a different fact from [`Independence::Shared`], and it is reported instead of
    /// independence: one account may hold separate allowances, and one allowance may be billed to
    /// separate accounts. Only the owner's declared account group is known here; a provider-reported
    /// account identifier would be stronger evidence, and this build records one only when a provider
    /// officially states it.
    SameAccount(String),
}

impl Independence {
    /// True when this candidate is confirmed *not* to draw on the exhausted group.
    pub fn is_confirmed(&self) -> bool {
        matches!(self, Independence::Confirmed)
    }

    /// True when the candidate is known to share the exhausted allowance.
    pub fn is_shared(&self) -> bool {
        matches!(self, Independence::Shared(_))
    }

    /// True when nothing establishes that this candidate's capacity is separate.
    pub fn is_unconfirmed(&self) -> bool {
        !matches!(self, Independence::Confirmed)
    }

    /// Localisation key for a status surface.
    pub fn label_key(&self) -> &'static str {
        match self {
            Independence::Confirmed => "workload.independence.confirmed",
            Independence::Unknown => "workload.independence.unknown",
            Independence::Shared(_) => "workload.independence.shared",
            Independence::SameAccount(_) => "workload.independence.same_account",
        }
    }
}

/// One candidate destination a paused workload could continue on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    pub connection_id: String,
    /// The catalogue id the handover would record.
    pub model_id: String,
    /// The name that would go in the request, which may repeat across connections.
    pub provider_model: String,
    /// The endpoint the work would be disclosed to. Shown to the owner because a handover is a
    /// disclosure, not an internal detail.
    pub base_url: String,
    pub kind: crate::providers::ProviderKind,
    /// The owner's label for the account this connection bills to, when one is set.
    pub account: Option<String>,
    /// The owner's classification, never inferred from price.
    pub local: bool,
    /// Quota groups this candidate shares. A candidate sharing the exhausted group's quota is not
    /// independent capacity, and the review says so rather than showing it as a fresh start.
    pub shared_quotas: Vec<String>,
    /// Whether this candidate's capacity is known to be separate from the exhausted one.
    ///
    /// A candidate that is known to share the exhausted allowance is never offered, so this is
    /// either [`Independence::Confirmed`] or [`Independence::Unknown`] here — and "unknown" is shown
    /// as unknown rather than as a fresh allowance.
    pub independence: Independence,
}

/// Rebind a capacity-paused workload through the existing router. The caller must
/// verify local weights or hold fresh disclosure approval for each exact candidate.
/// This function records the handover. The caller still projects fresh context and
/// uses the ordinary dispatch broker to send it.
pub fn resume_on_route(
    session: &mut crate::workload::Session<'_>,
    catalogue: &crate::model_catalog::ModelCatalog,
    ledger: &crate::quota::QuotaLedger,
    requirement: &crate::routing::Workload,
    now: i64,
    permits: impl FnMut(&crate::providers::ProviderConnection, &crate::providers::ResolvedModel) -> bool,
) -> Result<Option<crate::providers::ResolvedModel>, crate::workload::WorkloadError> {
    let Some(kind) = session.workload().capacity_pause.as_ref().map(Pause::kind) else {
        return Ok(None);
    };
    let Some(eligible) = eligible_replacements(session, catalogue, permits) else {
        return Ok(None);
    };
    let decision = crate::routing::choose(&eligible, ledger, requirement, now);
    let Some(binding) = decision
        .model_id()
        .and_then(|id| crate::providers::resolve(&eligible, id).ok())
    else {
        return Ok(None);
    };
    crate::executor::reconcile_after_interruption(session, "provider handover")?;
    session.hand_over_to(&binding.model_id, kind, now)?;
    Ok(Some(binding))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owner_threshold_round_trips_and_rejects_out_of_range_values() {
        use crate::config::Settings;
        assert_eq!(
            u8::from(Settings::default().agent.capacity_warning_percent),
            10
        );
        let configured = Settings::from_toml("[agent]\ncapacity_warning_percent = 15").unwrap();
        let threshold = configured.agent.capacity_warning_percent;
        assert_eq!(u8::from(threshold), 15);
        assert!(threshold.reached(Snapshot::new(1_500, None).unwrap()));
        assert!(!threshold.reached(Snapshot::new(1_501, None).unwrap()));
        assert!(Settings::from_toml("[agent]\ncapacity_warning_percent = 101").is_err());
        assert!(Snapshot::new(10_001, None).is_none());
    }

    #[test]
    fn a_configured_token_balance_can_trigger_a_warning_without_claiming_provider_percent() {
        let threshold = WarningThreshold::default();
        let snapshot = Snapshot::from_ledger(5, 50, Some(1_000)).unwrap();
        assert!(threshold.reached(snapshot));
        assert_eq!(snapshot.remaining_basis_points(), None);
        assert_eq!(snapshot.reset_at, Some(1_000));
        assert!(threshold.reached(Snapshot::new(0, None).unwrap()));
    }

    // ------------------------------------------------------------ the neutral report

    fn answered(provider: &str, windows: Vec<Window>) -> Report {
        Report {
            provider: provider.into(),
            availability: Availability::Answered,
            windows,
            credit: None,
            exhaustion: Exhaustion::NotReported,
            ordinary_usage: Some(true),
            observed_at: 1_000,
            stale_at: None,
        }
    }

    fn window(remaining_percent: u16, resets_at: Option<i64>) -> Window {
        Window {
            label: None,
            remaining_basis_points: remaining_percent * 100,
            duration_minutes: None,
            resets_at,
        }
    }

    #[test]
    fn the_strictest_window_governs_and_keeps_its_own_reset_time() {
        let report = answered(
            "codex",
            vec![
                window(42, Some(9_000)),
                window(0, Some(2_000)),
                window(90, None),
            ],
        );
        let strictest = report.strictest().cloned().unwrap();
        assert_eq!(strictest.remaining_basis_points, 0);
        assert_eq!(strictest.resets_at, Some(2_000));
        assert_eq!(
            report.snapshot(1_000).unwrap().remaining_basis_points(),
            Some(0)
        );
        assert_eq!(report.snapshot(1_000).unwrap().reset_at, Some(2_000));
    }

    #[test]
    fn a_used_percentage_becomes_a_remaining_share_inside_one_window_only() {
        // The provider states what it used; nothing here learns a token allowance.
        assert_eq!(remaining_basis_points(100), Some(0));
        assert_eq!(remaining_basis_points(58), Some(4_200));
        assert_eq!(remaining_basis_points(0), Some(10_000));
        assert_eq!(remaining_basis_points(101), None);
        let report = answered(
            "codex",
            vec![Window {
                label: None,
                // The adapter turns the provider's "100% used" into this window's remainder.
                remaining_basis_points: remaining_basis_points(100).unwrap(),
                duration_minutes: Some(300),
                resets_at: None,
            }],
        );
        let snapshot = report.snapshot(1_000).unwrap();
        assert_eq!(snapshot.remaining_basis_points(), Some(0));
        assert!(snapshot.is_exhausted());
    }

    #[test]
    fn an_unanswered_or_stale_probe_stays_unknown_instead_of_looking_healthy() {
        let unanswered = Report::unanswered("codex", "the app-server did not answer", 1_000);
        assert!(!unanswered.is_available());
        assert_eq!(unanswered.snapshot(1_000), None);
        assert!(!unanswered.is_exhausted());
        assert!(
            !WarningThreshold::default().reached(
                unanswered
                    .snapshot(1_000)
                    .unwrap_or_else(|| Snapshot::new(10_000, None).unwrap())
            )
        );

        let mut stale = answered("codex", vec![window(0, None)]);
        stale.stale_at = Some(2_000);
        assert!(stale.is_stale(2_000));
        assert!(stale.snapshot(1_999).is_some());
        assert_eq!(stale.snapshot(2_000), None);
    }

    #[test]
    fn provider_stated_exhaustion_stops_work_without_inventing_a_share() {
        let mut depleted = answered("codex", Vec::new());
        depleted.exhaustion = Exhaustion::Reached {
            kind: ExhaustionKind::CreditsDepleted,
        };
        depleted.ordinary_usage = Some(false);
        depleted.credit = Some(Credit {
            has_credits: false,
            unlimited: false,
            balance: Some("0".into()),
        });
        assert!(depleted.is_exhausted());
        let snapshot = depleted.snapshot(1_000).unwrap();
        assert_eq!(snapshot.remaining_basis_points(), None);
        assert!(snapshot.is_exhausted());
        // Every threshold, including an owner threshold of zero, is crossed by that statement.
        assert!(WarningThreshold::try_from(0u8).unwrap().reached(snapshot));

        // A provider that states nothing about exhaustion and reports no window has not told us
        // anything, so no safe point is invented.
        let quiet = answered("ollama", Vec::new());
        assert!(!quiet.is_exhausted());
        assert_eq!(quiet.snapshot(1_000), None);
    }

    #[test]
    fn a_provider_verdict_outranks_a_percentage_it_also_reported() {
        // The provider reports a healthy secondary window but states that ordinary usage is not
        // allowed. The verdict wins: 42% left is not permission to continue.
        let mut report = answered("codex", vec![window(42, Some(9_000)), window(90, None)]);
        report.ordinary_usage = Some(false);
        assert!(report.is_exhausted());
        let snapshot = report.snapshot(1_000).unwrap();
        assert!(snapshot.is_exhausted());
        assert_eq!(snapshot.remaining_basis_points(), None);
        // The reset time the provider did state is still carried, so the owner is told when the
        // window is expected to move rather than being told nothing.
        assert_eq!(snapshot.reset_at, Some(9_000));
        assert!(WarningThreshold::default().reached(snapshot));
    }

    #[test]
    fn an_unrecognised_exhaustion_kind_is_kept_verbatim_rather_than_rounded_away() {
        let mut report = answered("provider-x", Vec::new());
        report.exhaustion = Exhaustion::Reached {
            kind: ExhaustionKind::Unrecognised("workspace_member_usage_limit_reached".into()),
        };
        assert!(report.is_exhausted());
        let Exhaustion::Reached {
            kind: ExhaustionKind::Unrecognised(name),
        } = &report.exhaustion
        else {
            panic!("the provider's own kind must survive");
        };
        assert_eq!(name, "workspace_member_usage_limit_reached");
    }

    #[test]
    fn a_reading_survives_a_round_trip_so_a_status_surface_can_show_its_provenance() {
        let report = Report {
            provider: "codex".into(),
            availability: Availability::Answered,
            windows: vec![Window {
                label: Some("primary".into()),
                remaining_basis_points: 0,
                duration_minutes: Some(300),
                resets_at: Some(1_796_482_960),
            }],
            credit: Some(Credit {
                has_credits: false,
                unlimited: false,
                balance: Some("0".into()),
            }),
            exhaustion: Exhaustion::Reached {
                kind: ExhaustionKind::RateLimit,
            },
            ordinary_usage: Some(false),
            observed_at: 1_796_475_181,
            stale_at: Some(1_796_475_781),
        };
        let text = serde_json::to_string(&report).unwrap();
        assert_eq!(serde_json::from_str::<Report>(&text).unwrap(), report);
    }

    #[test]
    fn a_snapshot_without_a_stated_share_survives_its_own_round_trip() {
        let snapshot = Snapshot::exhausted(Some(4_000));
        let text = serde_json::to_string(&snapshot).unwrap();
        assert_eq!(serde_json::from_str::<Snapshot>(&text).unwrap(), snapshot);
        assert_eq!(snapshot.remaining_basis_points(), None);
        assert!(snapshot.is_exhausted());
    }

    #[test]
    fn handover_requires_an_eligible_alternative_and_fresh_disclosure_for_its_binding() {
        use crate::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
        use crate::providers::ProviderConnection;
        use crate::quota::QuotaLedger;
        use crate::routing;
        use crate::workload::{Journal, Session, Workload};

        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = chrono::Utc::now().timestamp();
        let mut record = Workload::new("capacity-handover", "perform the authorized task", now);
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        session.resume_with("exhausted", now).unwrap();
        let pause = Pause::on_capacity("exhausted", Snapshot::new(0, None).unwrap());
        session.checkpoint_pause(pause.clone(), now).unwrap();
        let model = |id: &str, connection: &str, context: u64| ModelProfile {
            id: id.into(),
            connection_id: connection.into(),
            model_id: id.into(),
            enabled: true,
            context_tokens: Some(context),
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        };
        let catalogue = ModelCatalog {
            models: vec![
                model("exhausted", "account-a", 8_192),
                model("same-connection", "account-a", 8_192),
                model("undersized", "account-b", 100),
                model("replacement", "account-b", 8_192),
            ],
            connections: vec![
                ProviderConnection::new("account-a", "https://a.example.test"),
                ProviderConnection::new("account-b", "https://b.example.test"),
            ],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: ["exhausted", "same-connection", "undersized", "replacement"]
                    .map(str::to_owned)
                    .to_vec(),
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        };
        let ledger = QuotaLedger::new(&[]).unwrap();
        let mut requirement = routing::Workload::text("chat", 128, 128);
        requirement.allow_remote = true;
        let refused = resume_on_route(
            &mut session,
            &catalogue,
            &ledger,
            &requirement,
            now,
            |connection, _| connection.id == "account-a",
        )
        .unwrap();
        assert_eq!(refused, None);
        assert_eq!(session.workload().capacity_pause.as_ref(), Some(&pause));
        let resumed = resume_on_route(
            &mut session,
            &catalogue,
            &ledger,
            &requirement,
            now,
            |connection, _| connection.base_url == "https://b.example.test",
        )
        .unwrap()
        .unwrap();
        assert_eq!(resumed.model_id, "replacement");
        assert_eq!(session.workload().provider.as_deref(), Some("replacement"));
        assert!(session.workload().capacity_pause.is_none());
    }

    #[test]
    fn every_kind_of_pause_reason_has_its_own_stable_identity() {
        let mut strings = std::collections::BTreeSet::new();
        let mut keys = std::collections::BTreeSet::new();
        for kind in PauseKind::ALL {
            assert!(
                strings.insert(kind.as_str()),
                "{kind:?} shares an identifier"
            );
            assert!(keys.insert(kind.label_key()), "{kind:?} shares a label key");
            assert!(kind.label_key().starts_with("workload.pause."));
        }
        assert_eq!(strings.len(), 8);
        assert_eq!(
            PauseKind::CapacityExhaustion.as_str(),
            "capacity_exhaustion"
        );
        assert_eq!(PauseKind::Unknown.as_str(), "unknown");
    }

    #[test]
    fn the_four_provider_side_reasons_are_the_ones_a_provider_caused() {
        for kind in PauseKind::ALL {
            let provider_side = matches!(
                kind,
                PauseKind::CapacityExhaustion
                    | PauseKind::ProviderUnavailable
                    | PauseKind::NetworkInterruption
                    | PauseKind::ProviderProcessEnded
            );
            assert_eq!(kind.is_provider_side(), provider_side, "{kind:?}");
        }
        // A cancellation and an orderly shutdown are not provider faults, and must never be
        // reported as "the provider ran out".
        assert!(!PauseKind::OwnerCancelled.is_provider_side());
        assert!(!PauseKind::ApplicationShutdown.is_provider_side());
        assert!(PauseKind::ProviderProcessEnded.is_provider_side());
    }

    #[test]
    fn a_cancellation_and_an_unexplained_pause_keep_the_work_stopped_until_a_person_decides() {
        for kind in PauseKind::ALL {
            let automatic = matches!(
                kind,
                PauseKind::CapacityExhaustion
                    | PauseKind::ProviderUnavailable
                    | PauseKind::NetworkInterruption
                    | PauseKind::ProviderProcessEnded
                    | PauseKind::ApplicationShutdown
            );
            assert_eq!(
                kind.continues_without_owner_decision(),
                automatic,
                "{kind:?}"
            );
        }
        // These three are the cases where resuming on its own would restart work somebody
        // stopped, or work nobody can explain.
        for kind in [
            PauseKind::OwnerCancelled,
            PauseKind::OtherVerified,
            PauseKind::Unknown,
        ] {
            assert!(!kind.continues_without_owner_decision(), "{kind:?}");
        }
    }

    #[test]
    fn an_unknown_reason_is_not_a_verified_one() {
        assert!(!PauseKind::Unknown.is_verified());
        assert!(PauseKind::ProviderUnavailable.is_verified());
        assert!(PauseKind::OwnerCancelled.is_verified());
        assert!(Pause::on_disappearance("p", PauseReason::unknown(), None).awaits_owner_decision());
        assert!(
            !Pause::on_disappearance("p", PauseReason::provider_unavailable("gone"), None)
                .awaits_owner_decision()
        );
    }

    #[test]
    fn a_journal_record_written_before_the_reason_existed_is_a_capacity_pause() {
        // The exact shape the previous schema produced: a provider and a snapshot, no reason.
        // Nothing else in this application ever wrote `capacity_pause`, so the only honest
        // reading of such a record is the capacity threshold that wrote it.
        let legacy = serde_json::json!({
            "provider": "account-a",
            "snapshot": Snapshot::new(1_500, Some(9_000)).unwrap(),
        });
        let pause: Pause = serde_json::from_value(legacy).unwrap();
        assert_eq!(pause.provider, "account-a");
        assert_eq!(pause.kind(), PauseKind::CapacityExhaustion);
        assert!(pause.reason.is_verified());
        assert!(!pause.awaits_owner_decision());
        // The reading itself survived, so the status surface can still show the share.
        assert_eq!(
            pause.snapshot.and_then(Snapshot::remaining_basis_points),
            Some(1_500)
        );
    }

    #[test]
    fn a_reason_this_build_does_not_know_stays_unknown_without_losing_the_record() {
        // A newer build (or a hand-edited journal) names a reason this one has never heard of.
        // Failing the whole deserialisation would cost the owner the recoverable record.
        let future = serde_json::json!({
            "provider": "account-a",
            "snapshot": null,
            "reason": { "kind": "quantum_flux_inversion", "detail": "unexpected" },
        });
        let pause: Pause = serde_json::from_value(future).unwrap();
        assert_eq!(pause.kind(), PauseKind::Unknown);
        assert_eq!(pause.provider, "account-a");
        assert!(pause.snapshot.is_none());
        assert!(
            pause.awaits_owner_decision(),
            "an unknown reason needs a person"
        );
    }

    #[test]
    fn a_disappeared_provider_never_appears_to_have_reported_its_capacity() {
        // The single most important distinction in this module: a process that died said
        // nothing, so there is no reading to show and no percentage to invent.
        let pause = Pause::on_disappearance(
            "account-a",
            PauseReason::provider_process_ended("exit status 137"),
            None,
        );
        assert!(pause.snapshot.is_none());
        assert_eq!(pause.kind(), PauseKind::ProviderProcessEnded);
        assert_eq!(
            pause.reason.detail.as_deref(),
            Some("exit status 137"),
            "the observation is kept, because it is evidence"
        );
        // A capacity pause always carries its reading.
        let capacity = Pause::on_capacity("account-b", Snapshot::new(0, None).unwrap());
        assert!(capacity.snapshot.is_some());
        assert_eq!(capacity.kind(), PauseKind::CapacityExhaustion);
    }

    #[test]
    fn an_observation_is_bounded_and_stripped_before_it_can_be_stored() {
        let noisy = format!("{}\u{0}\u{7}", "x".repeat(500));
        let pause =
            Pause::on_disappearance("account-a", PauseReason::network_interruption(noisy), None);
        let detail = pause.reason.detail.expect("the observation is kept");
        assert_eq!(detail.chars().count(), MAX_OBSERVATION_CHARS);
        assert!(!detail.chars().any(char::is_control));
        // An empty observation is a missing observation, not an empty string in the journal.
        let blank =
            Pause::on_disappearance("account-a", PauseReason::other_verified("  \u{0} "), None);
        assert!(blank.reason.detail.is_none());
        assert_eq!(blank.kind(), PauseKind::OtherVerified);
    }

    #[test]
    fn a_pause_round_trips_through_the_journal_with_its_reason_and_reading() {
        for pause in [
            Pause::on_capacity("account-a", Snapshot::new(400, Some(1_000)).unwrap()),
            Pause::on_disappearance(
                "account-b",
                PauseReason::provider_unavailable("probe timed out"),
                None,
            ),
            Pause::on_disappearance("account-c", PauseReason::owner_cancelled(), None),
            Pause::on_disappearance("account-d", PauseReason::application_shutdown(), None),
            Pause::on_disappearance("account-e", PauseReason::unknown(), None),
        ] {
            let text = serde_json::to_string(&pause).unwrap();
            let back: Pause = serde_json::from_str(&text).unwrap();
            assert_eq!(back, pause, "the record survived {text}");
        }
        // An absent reading is absent on the wire too, rather than serialised as a fake one.
        let text = serde_json::to_string(&Pause::on_disappearance(
            "account-b",
            PauseReason::unknown(),
            None,
        ))
        .unwrap();
        assert!(!text.contains("snapshot"), "{text}");
    }

    #[test]
    fn a_connection_sharing_the_exhausted_capacity_group_is_never_an_alternative() {
        // The limitation this replaces: the account was only ever a label. An explicitly configured
        // shared-capacity group is a real relationship, and moving work inside one group would move
        // the failure rather than the work.
        use crate::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
        use crate::providers::{ProviderConnection, ProviderKind};
        use crate::workload::{Journal, Session, Workload};

        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("group", "publish the report", now);
        let grouped = |id: &str, url: &str, group: Option<&str>| {
            let mut connection = ProviderConnection::new(id, url);
            connection.kind = ProviderKind::Ollama;
            connection.quota_group = group.map(str::to_string);
            connection
        };
        let model = |id: &str, connection: &str| ModelProfile {
            id: id.into(),
            connection_id: connection.into(),
            model_id: id.into(),
            enabled: true,
            context_tokens: Some(8_192),
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        };
        let catalogue = ModelCatalog {
            models: vec![
                model("primary", "shared-a"),
                model("sibling", "shared-b"),
                model("separate", "other"),
                model("unknown", "unlabelled"),
            ],
            connections: vec![
                grouped("shared-a", "https://a.example.test", Some("team-plan")),
                grouped("shared-b", "https://b.example.test", Some("team-plan")),
                grouped("other", "https://c.example.test", Some("personal")),
                grouped("unlabelled", "https://d.example.test", None),
            ],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: vec![
                    "primary".to_owned(),
                    "sibling".to_owned(),
                    "separate".to_owned(),
                    "unknown".to_owned(),
                ],
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        };
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        session
            .add(crate::workload::StepSpec::new("write", "write it").accepting("written"))
            .unwrap();
        session
            .checkpoint_pause(
                Pause::on_capacity("primary", Snapshot::new(0, None).unwrap()),
                now,
            )
            .unwrap();
        let mut requirement = crate::routing::Workload::text("chat", 128, 128);
        requirement.allow_remote = true;
        let reviewed = review_replacements(
            &session,
            &catalogue,
            &crate::quota::QuotaLedger::new(&[]).unwrap(),
            &requirement,
            now,
            |_, _| true,
        );
        let ids: Vec<&str> = reviewed
            .iter()
            .map(|candidate| candidate.model_id.as_str())
            .collect();
        // The sibling in the same group is gone; everything else is offered, in router order.
        assert!(
            !ids.contains(&"sibling"),
            "same group, same allowance: {ids:?}"
        );
        assert_eq!(ids, vec!["separate", "unknown"]);
        // A different stated group is confirmed independence; no group at all is *unknown*, never
        // "independent".
        assert_eq!(
            reviewed[0].independence,
            Independence::Confirmed,
            "two stated groups establish that the allowances are separate"
        );
        assert_eq!(
            reviewed[1].independence,
            Independence::Unknown,
            "an unstated relationship is not presented as independent capacity"
        );
        assert!(
            reviewed[0]
                .independence
                .label_key()
                .starts_with("workload.independence.")
        );
    }

    #[test]
    fn one_account_is_reported_as_one_account_and_not_as_independence() {
        // The distinction the separation of identity asks for: billing identity is not capacity.
        use crate::providers::ProviderConnection;
        let connection = |account: Option<&str>, quota: Option<&str>| {
            let mut connection = ProviderConnection::new("c", "https://example.test");
            connection.account_group = account.map(str::to_string);
            connection.quota_group = quota.map(str::to_string);
            connection
        };
        // Two connections billed to one account, with no stated capacity relationship: this is
        // reported as what it is, not as independent capacity.
        assert_eq!(
            independence_of(
                &connection(Some("acme"), None),
                &connection(Some("acme"), None)
            ),
            Independence::SameAccount("acme".into())
        );
        assert!(Independence::SameAccount("acme".into()).is_unconfirmed());
        // Stated, different capacity groups outrank the account statement: the allowances are
        // separate even though the bill is shared.
        assert_eq!(
            independence_of(
                &connection(Some("acme"), Some("plan-a")),
                &connection(Some("acme"), Some("plan-b"))
            ),
            Independence::Confirmed
        );
        assert!(!Independence::Confirmed.is_unconfirmed());
        // A shared capacity group is never eligible, so the account statement cannot soften it.
        assert_eq!(
            independence_of(
                &connection(Some("acme"), Some("plan-a")),
                &connection(Some("acme"), Some("plan-a"))
            ),
            Independence::Shared("plan-a".into())
        );
        // Silence on both sides stays unknown.
        assert_eq!(
            independence_of(&connection(None, None), &connection(None, None)),
            Independence::Unknown
        );
    }

    #[test]
    fn a_shared_capacity_group_is_compared_only_between_stated_groups() {
        use crate::providers::ProviderConnection;
        let connection = |group: Option<&str>| {
            let mut connection = ProviderConnection::new("c", "https://example.test");
            connection.quota_group = group.map(str::to_string);
            connection
        };
        assert!(shares_capacity_group(
            &connection(Some("plan")),
            &connection(Some("plan"))
        ));
        assert!(!shares_capacity_group(
            &connection(Some("plan")),
            &connection(Some("other"))
        ));
        // Silence is not a relationship: a connection without a group is not claimed to share one,
        // and it is not claimed to be independent either.
        assert!(!shares_capacity_group(
            &connection(None),
            &connection(Some("plan"))
        ));
        assert!(!shares_capacity_group(&connection(None), &connection(None)));
        assert_eq!(
            independence_of(&connection(None), &connection(Some("plan"))),
            Independence::Unknown
        );
        assert_eq!(
            independence_of(&connection(Some("plan")), &connection(Some("plan"))),
            Independence::Shared("plan".into())
        );
    }

    #[test]
    fn reviewing_replacements_changes_nothing_and_promises_only_what_the_handover_would_do() {
        use crate::model_catalog::{Capability, ModelCatalog, ModelProfile, RoutingPreference};
        use crate::providers::ProviderConnection;
        use crate::quota::QuotaLedger;
        use crate::routing;
        use crate::workload::{Journal, Session, Workload};

        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("review", "perform the authorized task", now);
        let mut session = Session::open(&mut record, &journal, now).unwrap();
        session.resume_with("exhausted", now).unwrap();
        session
            .checkpoint_pause(
                Pause::on_disappearance(
                    "exhausted",
                    PauseReason::provider_process_ended("exit status 137"),
                    None,
                ),
                now,
            )
            .unwrap();
        let model = |id: &str, connection: &str| ModelProfile {
            id: id.into(),
            connection_id: connection.into(),
            model_id: id.into(),
            enabled: true,
            context_tokens: Some(8_192),
            capabilities: [Capability::Text].into_iter().collect(),
            ..ModelProfile::default()
        };
        let catalogue = ModelCatalog {
            models: vec![
                model("exhausted", "account-a"),
                model("same-connection", "account-a"),
                model("replacement", "account-b"),
                model("another", "account-c"),
            ],
            connections: vec![
                ProviderConnection::new("account-a", "https://a.example.test"),
                ProviderConnection::new("account-b", "https://b.example.test"),
                ProviderConnection::new("account-c", "https://c.example.test"),
            ],
            routes: vec![RoutingPreference {
                task: "chat".into(),
                model_ids: ["exhausted", "same-connection", "replacement", "another"]
                    .map(str::to_owned)
                    .to_vec(),
                ..RoutingPreference::default()
            }],
            ..ModelCatalog::default()
        };
        let ledger = QuotaLedger::new(&[]).unwrap();
        let mut requirement = routing::Workload::text("chat", 128, 128);
        requirement.allow_remote = true;
        let before = serde_json::to_string(session.workload()).unwrap();

        let reviewed =
            review_replacements(&session, &catalogue, &ledger, &requirement, now, |_, _| {
                true
            });
        assert_eq!(
            reviewed
                .iter()
                .map(|candidate| candidate.model_id.as_str())
                .collect::<Vec<_>>(),
            vec!["replacement", "another"],
            "the failed connection and its other model are not candidates"
        );
        assert_eq!(reviewed[0].connection_id, "account-b");
        assert_eq!(reviewed[0].base_url, "https://b.example.test");
        // The review read the record and wrote nothing at all.
        assert_eq!(
            serde_json::to_string(session.workload()).unwrap(),
            before,
            "reviewing a replacement must not move the workload"
        );
        assert!(session.workload().capacity_pause.is_some());

        // A destination nobody authorized is not offered.
        let refused =
            review_replacements(&session, &catalogue, &ledger, &requirement, now, |c, _| {
                c.id == "account-a"
            });
        assert!(refused.is_empty());

        // The first reviewed candidate is exactly what the real handover then picks.
        let moved = resume_on_route(
            &mut session,
            &catalogue,
            &ledger,
            &requirement,
            now,
            |c, _| c.id == "account-b",
        )
        .unwrap()
        .expect("an authorized destination exists");
        assert_eq!(moved.model_id, reviewed[0].model_id);
        assert_eq!(moved.connection_id, reviewed[0].connection_id);
    }

    #[test]
    fn a_workload_that_is_not_paused_has_no_replacements_to_review() {
        use crate::model_catalog::ModelCatalog;
        use crate::quota::QuotaLedger;
        use crate::routing;
        use crate::workload::{Journal, Session, Workload};

        let profile = tempfile::tempdir().unwrap();
        let journal = Journal::in_profile(profile.path());
        let now = 1_000;
        let mut record = Workload::new("running", "do the work", now);
        let session = Session::open(&mut record, &journal, now).unwrap();
        let ledger = QuotaLedger::new(&[]).unwrap();
        let mut requirement = routing::Workload::text("chat", 128, 128);
        requirement.allow_remote = true;
        assert!(
            review_replacements(
                &session,
                &ModelCatalog::default(),
                &ledger,
                &requirement,
                now,
                |_, _| true
            )
            .is_empty()
        );
    }
}
