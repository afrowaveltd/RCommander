//! Structured capacity evidence for an executor safe point.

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
}

impl Snapshot {
    /// The provider's remaining percentage in hundredths of a percent.
    pub fn new(remaining_basis_points: u16, reset_at: Option<i64>) -> Option<Self> {
        (remaining_basis_points <= 10_000).then_some(Self {
            reading: Reading::ReportedPercentage(remaining_basis_points),
            reset_at,
        })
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
            Reading::LedgerTokens { .. } => None,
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
        }
    }
}

/// Why further work is paused, recorded in the existing workload journal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pause {
    pub provider: String,
    pub snapshot: Snapshot,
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
