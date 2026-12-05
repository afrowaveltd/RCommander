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
}
