//! What the Capacity & Billing view renders, derived only from durable facts (priority 1, Phase
//! 39.2–39.3).
//!
//! The rules this module exists to enforce are about *epistemic honesty*, and each of them is a
//! decision made here rather than in the drawing code:
//!
//! * **A measurement and an estimate are different rows.** Tokens booked by this application's ledger
//!   are measured. A cost computed from those tokens at the owner's configured prices is an estimate
//!   and is labelled as one, with the prices it used. A provider's monetary balance is neither: it is
//!   the provider's own statement, quoted in the provider's own currency.
//! * **Money is never turned into an allowance.** No percentage is derived from a balance, and no
//!   balance is derived from a percentage.
//! * **Currencies are never aggregated.** Two balances in two currencies stay two lines; summing them
//!   would invent an exchange rate nobody stated.
//! * **A shared group is reported once.** Connections the owner declared to share an allowance are
//!   grouped, and the group's usage is counted once rather than once per member.
//! * **Unsupported is absent.** A kind that documents no balance gets no balance row at all, rather
//!   than a row of "N/A".
//! * **Unknown, unavailable, stale, exhausted and unconfigured are different states.** Each has its
//!   own variant and its own wording.
//!
//! Nothing here performs I/O. A balance reading is supplied by the caller, which is what keeps the
//! window off the network: the view never asks a provider anything.

use rc_core::model_catalog::{ModelCatalog, ModelProfile};
use rc_core::providers::ProviderKind;
use rc_core::quota::{Charge, QuotaLedger, Remaining, UsageSplit};

/// A reading older than this is reported as stale rather than as current.
pub const STALE_AFTER_SECONDS: i64 = 15 * 60;

/// Whether a number is measured, estimated, or not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nature {
    /// Observed and booked by this application.
    Measured,
    /// Computed from measurements and the owner's configured prices. Never a provider figure.
    Estimated,
    /// The provider's own statement, quoted as it gave it.
    Reported,
}

impl Nature {
    /// Localisation key naming what kind of number this is.
    pub fn label_key(self) -> &'static str {
        match self {
            Nature::Measured => "billing.nature.measured",
            Nature::Estimated => "billing.nature.estimated",
            Nature::Reported => "billing.nature.reported",
        }
    }
}

/// The state of one reading, as distinct facts rather than one grey "unknown".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reading {
    /// Known, and current.
    Current,
    /// Known, but older than [`STALE_AFTER_SECONDS`] relative to the view's clock.
    Stale { age_seconds: i64 },
    /// The provider said no ordinary usage remains.
    Exhausted,
    /// The provider could not be asked, with a bounded reason.
    Unavailable { reason: String },
    /// Nothing has been read yet, and nothing is configured to read it.
    Unconfigured { reason: String },
    /// A reading exists in principle and this build cannot state it.
    Unknown { reason: String },
}

impl Reading {
    /// Localisation key for the state.
    pub fn label_key(&self) -> &'static str {
        match self {
            Reading::Current => "billing.state.current",
            Reading::Stale { .. } => "billing.state.stale",
            Reading::Exhausted => "billing.state.exhausted",
            Reading::Unavailable { .. } => "billing.state.unavailable",
            Reading::Unconfigured { .. } => "billing.state.unconfigured",
            Reading::Unknown { .. } => "billing.state.unknown",
        }
    }

    /// The bounded explanation behind the state, when there is one.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Reading::Stale { .. } => None,
            Reading::Unavailable { reason }
            | Reading::Unconfigured { reason }
            | Reading::Unknown { reason } => Some(reason),
            Reading::Current | Reading::Exhausted => None,
        }
    }

    /// True when a status surface should draw a caution colour for this state.
    pub fn is_attention(&self) -> bool {
        matches!(
            self,
            Reading::Stale { .. }
                | Reading::Exhausted
                | Reading::Unavailable { .. }
                | Reading::Unconfigured { .. }
        )
    }
}

/// Where a reading came from, and when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    /// Who produced it, in bounded words (`deepseek balance endpoint`, `this application's ledger`).
    pub source: String,
    /// Unix seconds when it was taken.
    pub at: i64,
}

/// One provider-reported monetary balance, in one currency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BalanceRow {
    /// The connection it belongs to.
    pub connection: String,
    /// The provider's own currency code. Never converted, never summed with another.
    pub currency: String,
    /// The provider's own figure, as text.
    pub total: String,
    pub granted: Option<String>,
    pub topped_up: Option<String>,
    /// The provider's statement about whether the account may use the API.
    pub available: bool,
    pub state: Reading,
    pub provenance: Provenance,
}

/// One owner-configured allowance, with what has been spent from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BudgetRow {
    /// The quota id the owner configured.
    pub id: String,
    /// The models that book against it, in catalogue order.
    pub models: Vec<String>,
    /// The configured allowance in tokens.
    pub limit: u64,
    /// The period the allowance covers, as the owner configured it.
    pub period: String,
    /// What is left, when the ledger can say.
    pub remaining: Option<u64>,
    /// When the allowance rolls over, when the ledger can say.
    pub reset_at: Option<i64>,
    /// The state of the remaining figure.
    pub state: Reading,
    /// Tokens booked inside the current window: measured.
    pub used_tokens: u64,
    /// Requests booked inside the current window.
    pub requests: u64,
    /// Charges inside the window that carry a split, so the input/output parts are measured.
    pub split_charges: u64,
    /// Prompt tokens measured inside the window.
    pub input_tokens: u64,
    /// Answer tokens measured inside the window.
    pub output_tokens: u64,
    /// Estimated monetary cost of the measured usage, when prices are configured for every model.
    ///
    /// `None` means no estimate is possible: at least one booking model states no price, and this
    /// build does not invent one. The reason is in `estimate_state`.
    pub estimate_micros: Option<u64>,
    /// The state of the estimate.
    pub estimate_state: Reading,
    /// The prices the estimate used, as bounded text, so the owner can see its basis.
    pub estimate_basis: Vec<String>,
}

/// A rate limit this application is currently waiting out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimitRow {
    /// The scope the limit applies to (`model:<id>` or a quota id).
    pub scope: String,
    /// Unix seconds when the wait ends.
    pub until: i64,
    /// What established the wait (`retry_after`, `reset`, or a conservative default).
    pub evidence: String,
    pub state: Reading,
}

/// Connections the owner declared to share an allowance or an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupRow {
    /// The owner's group name.
    pub group: String,
    /// True when this is a capacity group, false when it is a billing/account group.
    pub capacity: bool,
    pub members: Vec<String>,
    /// True when every model in the group books against one quota.
    ///
    /// False means this application's own figures would count the group's usage more than once.
    pub books_together: bool,
}

/// One row of the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BillingRow {
    Balance(BalanceRow),
    Budget(BudgetRow),
    Limit(LimitRow),
    Group(GroupRow),
}

impl BillingRow {
    /// A stable identifier for the row, for drawing and for tests.
    pub fn key(&self) -> String {
        match self {
            BillingRow::Balance(row) => format!("balance:{}:{}", row.connection, row.currency),
            BillingRow::Budget(row) => format!("budget:{}", row.id),
            BillingRow::Limit(row) => format!("limit:{}", row.scope),
            BillingRow::Group(row) => {
                format!(
                    "group:{}:{}",
                    if row.capacity { "capacity" } else { "billing" },
                    row.group
                )
            }
        }
    }
}

/// One balance reading the application obtained, supplied to the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BalanceReading {
    pub connection: String,
    pub currency: String,
    pub total: String,
    pub granted: Option<String>,
    pub topped_up: Option<String>,
    pub available: bool,
    pub at: i64,
    pub source: String,
}

/// Everything the view needs.
pub struct Inputs<'a> {
    pub catalogue: &'a ModelCatalog,
    pub ledger: &'a QuotaLedger,
    /// Balances the application actually read. A connection with none gets no balance row.
    pub balances: &'a [BalanceReading],
    pub now: i64,
}

/// True when this kind documents a read-only monetary balance.
///
/// Public because the application asks the same question before it starts a read: a connection whose
/// kind documents no balance is never asked for one.
pub fn documents_balance(kind: ProviderKind) -> bool {
    matches!(kind, ProviderKind::DeepSeek | ProviderKind::OllamaCloud)
}

/// Build the rows for the view.
///
/// The order is deliberate: money first (what the owner is paying with), then allowances (what has
/// been spent), then limits (what is blocked right now), then groups (which figures share a source).
pub fn rows(inputs: &Inputs<'_>) -> Vec<BillingRow> {
    let mut rows = Vec::new();
    rows.extend(balance_rows(inputs));
    rows.extend(budget_rows(inputs));
    rows.extend(limit_rows(inputs));
    rows.extend(group_rows(inputs.catalogue));
    rows
}

/// One row per provider-reported balance, per currency.
fn balance_rows(inputs: &Inputs<'_>) -> Vec<BillingRow> {
    let mut rows: Vec<BillingRow> = Vec::new();
    for connection in &inputs.catalogue.connections {
        if !documents_balance(connection.kind) {
            // A kind that documents no balance gets no row: not "N/A", not zero.
            continue;
        }
        let readings: Vec<&BalanceReading> = inputs
            .balances
            .iter()
            .filter(|reading| reading.connection == connection.id)
            .collect();
        if readings.is_empty() {
            rows.push(BillingRow::Balance(BalanceRow {
                connection: connection.id.clone(),
                // No currency is stated because nothing was read.
                currency: String::new(),
                total: String::new(),
                granted: None,
                topped_up: None,
                available: false,
                state: Reading::Unconfigured {
                    reason: "no balance has been read for this connection".to_string(),
                },
                provenance: Provenance {
                    source: "this application".to_string(),
                    at: inputs.now,
                },
            }));
            continue;
        }
        for reading in readings {
            let age = inputs.now.saturating_sub(reading.at);
            let state = if !reading.available {
                Reading::Exhausted
            } else if age >= STALE_AFTER_SECONDS {
                Reading::Stale { age_seconds: age }
            } else {
                Reading::Current
            };
            rows.push(BillingRow::Balance(BalanceRow {
                connection: connection.id.clone(),
                currency: reading.currency.clone(),
                total: reading.total.clone(),
                granted: reading.granted.clone(),
                topped_up: reading.topped_up.clone(),
                available: reading.available,
                state,
                provenance: Provenance {
                    source: reading.source.clone(),
                    at: reading.at,
                },
            }));
        }
    }
    rows
}

/// One row per owner-configured allowance.
fn budget_rows(inputs: &Inputs<'_>) -> Vec<BillingRow> {
    let mut rows = Vec::new();
    for quota in &inputs.catalogue.quotas {
        let charges = inputs.ledger.charges_in_window(&quota.id, inputs.now);
        let used_tokens = charges.iter().map(|charge| charge.tokens).sum::<u64>();
        let split: Vec<&Charge> = charges
            .iter()
            .filter(|charge| charge.usage.is_some())
            .collect();
        let input_tokens = split
            .iter()
            .filter_map(|charge| charge.usage.map(|usage| usage.input))
            .sum::<u64>();
        let output_tokens = split
            .iter()
            .filter_map(|charge| charge.usage.map(|usage| usage.output))
            .sum::<u64>();
        let models: Vec<&ModelProfile> = inputs
            .catalogue
            .models
            .iter()
            .filter(|model| model.quota_ids.contains(&quota.id))
            .collect();
        let (remaining, reset_at, state) = match inputs.ledger.remaining(&quota.id, inputs.now) {
            Remaining::Known { tokens, reset_at } => {
                let state = if tokens == 0 {
                    Reading::Exhausted
                } else {
                    Reading::Current
                };
                (Some(tokens), reset_at, state)
            }
            Remaining::Unknown(why) => (
                None,
                None,
                Reading::Unknown {
                    reason: match why {
                        rc_core::quota::UnknownRemaining::NotConfigured => {
                            "this allowance is no longer configured".to_string()
                        }
                        rc_core::quota::UnknownRemaining::ProviderDefinedWithoutReset => {
                            "the provider owns this window and its reset was never observed"
                                .to_string()
                        }
                    },
                },
            ),
        };
        let (estimate_micros, estimate_state, estimate_basis) = estimate(&split, &charges, &models);
        rows.push(BillingRow::Budget(BudgetRow {
            id: quota.id.clone(),
            models: models.iter().map(|model| model.id.clone()).collect(),
            limit: quota.tokens,
            period: format!("{:?}", quota.period).to_lowercase(),
            remaining,
            reset_at,
            state,
            used_tokens,
            requests: charges.len() as u64,
            split_charges: split.len() as u64,
            input_tokens,
            output_tokens,
            estimate_micros,
            estimate_state,
            estimate_basis,
        }));
    }
    rows
}

/// The estimated monetary cost of the measured usage, when every booking model states its prices.
///
/// The estimate is only possible for charges that carry a split: a total alone cannot be priced,
/// because input and output are priced differently. The function says so rather than estimating from
/// the total as if it were all input.
fn estimate(
    split: &[&Charge],
    charges: &[Charge],
    models: &[&ModelProfile],
) -> (Option<u64>, Reading, Vec<String>) {
    if charges.is_empty() {
        return (
            Some(0),
            Reading::Current,
            vec!["no usage in this window".to_string()],
        );
    }
    if split.len() < charges.len() {
        return (
            None,
            Reading::Unknown {
                reason: "part of this usage was booked as a total, so no estimate covers all of it"
                    .to_string(),
            },
            Vec::new(),
        );
    }
    if models.is_empty() {
        return (
            None,
            Reading::Unconfigured {
                reason: "no model books against this allowance".to_string(),
            },
            Vec::new(),
        );
    }
    let mut basis = Vec::new();
    let mut priced = true;
    for model in models {
        let configured = model.prices != rc_core::model_catalog::TokenPrices::default();
        basis.push(format!(
            "{}: {}",
            model.id,
            if configured {
                "configured prices"
            } else {
                "no price configured"
            }
        ));
        priced &= configured;
    }
    if !priced {
        // An estimate that silently ignored an unpriced model would understate the cost.
        return (
            None,
            Reading::Unconfigured {
                reason: "at least one booking model has no configured price".to_string(),
            },
            basis,
        );
    }
    // The ledger does not record which model booked a charge, so the estimate applies the *highest*
    // configured rate among the booking models. An estimate that can only err in the expensive
    // direction is the honest one to show.
    let mut prices = rc_core::model_catalog::TokenPrices::default();
    for model in models {
        prices.input = Some(
            prices
                .input
                .unwrap_or(0)
                .max(model.prices.input.unwrap_or(0)),
        );
        prices.output = Some(
            prices
                .output
                .unwrap_or(0)
                .max(model.prices.output.unwrap_or(0)),
        );
    }
    let mut micros = 0u64;
    for charge in split {
        if let Some(UsageSplit { input, output }) = charge.usage
            && let Some(cost) = prices.estimate(input, 0, output)
        {
            micros = micros.saturating_add(cost);
        }
    }
    basis.push(
        "an upper bound: the highest configured rate among the models in this group".to_string(),
    );
    (Some(micros), Reading::Current, basis)
}

/// Rate limits this application is waiting out.
fn limit_rows(inputs: &Inputs<'_>) -> Vec<BillingRow> {
    let mut rows = Vec::new();
    for wait in inputs.ledger.active_waits(inputs.now) {
        let age = inputs.now.saturating_sub(wait.at);
        rows.push(BillingRow::Limit(LimitRow {
            scope: wait.scope.clone(),
            until: wait.until,
            evidence: format!("{:?}", wait.evidence).to_lowercase(),
            state: if wait.until <= inputs.now {
                Reading::Current
            } else if age > STALE_AFTER_SECONDS {
                // A wait recorded long ago and still running is reported as stale rather than as a
                // fact about the provider's current state.
                Reading::Stale { age_seconds: age }
            } else {
                Reading::Current
            },
        }));
    }
    rows
}

/// Declared capacity and account groups.
fn group_rows(catalogue: &ModelCatalog) -> Vec<BillingRow> {
    let mut rows = Vec::new();
    for group in catalogue.shared_quota_groups() {
        rows.push(BillingRow::Group(GroupRow {
            group: group.group,
            capacity: true,
            members: group.connections,
            books_together: group.books_together,
        }));
    }
    let mut accounts: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for connection in &catalogue.connections {
        if let Some(group) = connection
            .account_group
            .as_deref()
            .filter(|group| !group.trim().is_empty())
        {
            accounts
                .entry(group.to_string())
                .or_default()
                .push(connection.id.clone());
        }
    }
    for (group, members) in accounts {
        if members.len() < 2 {
            continue;
        }
        rows.push(BillingRow::Group(GroupRow {
            group,
            capacity: false,
            members,
            // An account group says nothing about capacity, so it makes no claim about booking.
            books_together: true,
        }));
    }
    rows
}

#[cfg(test)]
mod tests;
