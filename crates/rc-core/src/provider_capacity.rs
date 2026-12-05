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
    pub snapshot: Snapshot,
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
    mut permits: impl FnMut(
        &crate::providers::ProviderConnection,
        &crate::providers::ResolvedModel,
    ) -> bool,
) -> Result<Option<crate::providers::ResolvedModel>, crate::workload::WorkloadError> {
    let Some(pause) = session.workload().capacity_pause.as_ref() else {
        return Ok(None);
    };
    let Some(previous) = catalogue
        .models
        .iter()
        .find(|model| model.id == pause.provider)
        .and_then(|model| {
            catalogue
                .connections
                .iter()
                .find(|connection| connection.id == model.connection_id)
        })
    else {
        return Ok(None);
    };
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
                        && permits(connection, &binding)
                })
        });
    }
    let decision = crate::routing::choose(&eligible, ledger, requirement, now);
    let Some(binding) = decision
        .model_id()
        .and_then(|id| crate::providers::resolve(&eligible, id).ok())
    else {
        return Ok(None);
    };
    crate::executor::reconcile_after_interruption(session, "provider capacity handover")?;
    session.resume_with(&binding.model_id, now)?;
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
        let pause = Pause {
            provider: "exhausted".into(),
            snapshot: Snapshot::new(0, None).unwrap(),
        };
        session.checkpoint_capacity(pause.clone(), now).unwrap();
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
}
