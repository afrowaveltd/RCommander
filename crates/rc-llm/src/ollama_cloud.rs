//! Ollama Cloud's documented read-only account readings (priority 3).
//!
//! Two documented endpoints carry the facts a status surface is allowed to show:
//! [`GET /api/balance`](https://docs.ollama.com/api/balance) and
//! [`GET /api/usage`](https://docs.ollama.com/api/usage?range=24h). Neither is a private dashboard and
//! neither is scraped: they are the interface the provider publishes, and this module reads exactly
//! what they state.
//!
//! Three properties are structural.
//!
//! **A percentage is only what the provider reported.** Current plans return a monetary balance; older
//! "legacy" plans return `session` and `weekly` windows with a `remaining_percent` and a `resets_at`.
//! When the provider states a percentage it is used as one; when it states money only, no percentage is
//! derived from it.
//!
//! **Money stays money.** `balance_usd` and `allowance_usd` are kept in US dollars as the provider gave
//! them. Nothing is converted, and the included and purchased balances are never summed into a figure
//! the provider did not state.
//!
//! **Nothing is invented when an endpoint is absent.** A plan that does not offer a reading produces
//! an "unavailable" outcome with the reason, not a zero.

use rc_core::provider_capacity::{
    Availability, Credit, Exhaustion, ExhaustionKind, Report, Snapshot, Window,
};
use serde_json::Value;

/// One monetary balance the provider stated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Money {
    /// The provider's own unit. Ollama reports US dollars.
    pub currency: &'static str,
    /// The provider's own figure, kept as text so it is quoted rather than recomputed.
    pub amount: String,
}

/// One quota window the provider stated, with its own remaining share and reset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PercentWindow {
    /// The provider's name for this window (`session`, `weekly`).
    pub label: String,
    /// Remaining share in hundredths of a percent, exactly as stated.
    pub remaining_basis_points: u16,
    /// Unix seconds when it resets, when the provider stated a time.
    pub resets_at: Option<i64>,
}

/// What `/api/balance` stated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Balance {
    /// The included-plan balance, when the plan states one.
    pub included: Option<Money>,
    /// The plan's allowance for the period, when it states one.
    pub allowance: Option<Money>,
    /// Credits bought on top of the plan, when any remain.
    pub purchased: Option<Money>,
    /// The plan period, when stated.
    pub period: Option<(i64, i64)>,
    /// Percent windows on a legacy plan.
    pub windows: Vec<PercentWindow>,
}

impl Balance {
    /// True when the provider stated nothing at all.
    pub fn is_empty(&self) -> bool {
        self.included.is_none()
            && self.allowance.is_none()
            && self.purchased.is_none()
            && self.windows.is_empty()
    }

    /// The reading the executor's threshold may act on.
    ///
    /// A percent window is a provider-stated share, so it becomes the snapshot. A monetary balance is
    /// not a share and never becomes one, so a plan with money only yields `None`.
    pub fn snapshot(&self) -> Option<Snapshot> {
        let strictest = self
            .windows
            .iter()
            .min_by_key(|window| window.remaining_basis_points)?;
        Snapshot::new(strictest.remaining_basis_points, strictest.resets_at)
    }

    /// Turn the answer into the provider-neutral [`Report`] the capacity seam consumes.
    pub fn report(&self, provider: &str, now: i64, stale_at: Option<i64>) -> Report {
        let credit = self
            .included
            .clone()
            .or(self.purchased.clone())
            .map(|money| {
                Credit {
                    has_credits: !money.amount.is_empty()
                        && money.amount != "0"
                        && money.amount != "0.0",
                    unlimited: false,
                    // The provider's own text, with its own unit beside it.
                    balance: Some(format!("{} {}", money.amount, money.currency)),
                }
            });
        // A plan that states an exhausted balance is a provider-stated exhaustion. A plan that states
        // money only is *not* interpreted as exhaustion unless the figure reads as zero.
        let exhaustion = match &credit {
            Some(credit) if !credit.has_credits && !credit.unlimited => Exhaustion::Reached {
                kind: ExhaustionKind::CreditsDepleted,
            },
            _ => Exhaustion::NotReported,
        };
        Report {
            provider: provider.to_string(),
            availability: Availability::Answered,
            windows: self
                .windows
                .iter()
                .map(|window| Window {
                    label: Some(window.label.clone()),
                    remaining_basis_points: window.remaining_basis_points,
                    duration_minutes: None,
                    resets_at: window.resets_at,
                })
                .collect(),
            credit,
            exhaustion,
            ordinary_usage: None,
            observed_at: now,
            stale_at,
        }
    }
}

/// Why a reading could not be produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BalanceError {
    /// The provider answered with something this build does not understand.
    Malformed(String),
    /// The endpoint is not offered for this account or plan.
    Unavailable(String),
}

impl BalanceError {
    /// A bounded, non-secret reason.
    pub fn reason(&self) -> String {
        match self {
            BalanceError::Malformed(detail) => format!("ollama.balance.malformed: {detail}"),
            BalanceError::Unavailable(detail) => format!("ollama.balance.unavailable: {detail}"),
        }
    }
}

/// Read a `/api/balance` body.
///
/// Both documented shapes are accepted: a current plan states `included` and `purchased` money, and a
/// legacy plan states `session` and `weekly` percent windows. A body that states neither is refused
/// rather than guessed at.
pub fn parse_balance(value: &Value) -> Result<Balance, BalanceError> {
    let Some(body) = value.as_object() else {
        return Err(BalanceError::Malformed("not a JSON object".into()));
    };
    let included = body
        .get("included")
        .and_then(|included| included.get("balance_usd"))
        .and_then(number_text)
        .map(|amount| Money {
            currency: "USD",
            amount,
        });
    let allowance = body
        .get("included")
        .and_then(|included| included.get("allowance_usd"))
        .and_then(number_text)
        .map(|amount| Money {
            currency: "USD",
            amount,
        });
    let purchased = body
        .get("purchased")
        .and_then(|purchased| purchased.get("balance_usd"))
        .and_then(number_text)
        .map(|amount| Money {
            currency: "USD",
            amount,
        });
    let period = body
        .get("included")
        .and_then(|included| included.get("period"))
        .map(|period| {
            (
                period.get("from").and_then(timestamp),
                period.get("until").and_then(timestamp),
            )
        })
        .filter(|(from, until)| from.is_some() || until.is_some())
        .map(|(from, until)| (from.unwrap_or(0), until.unwrap_or(0)));
    let mut windows = Vec::new();
    if let Some(included) = body.get("included") {
        for label in ["session", "weekly"] {
            let Some(window) = included.get(label) else {
                continue;
            };
            let Some(percent) = window.get("remaining_percent").and_then(percent_of) else {
                // A window whose percentage this build cannot read is reported as unreadable rather
                // than dropped: silently losing a stated limit would be worse than saying so.
                return Err(BalanceError::Malformed(format!(
                    "the {label} window states no usable remaining_percent"
                )));
            };
            windows.push(PercentWindow {
                label: label.to_string(),
                remaining_basis_points: percent,
                resets_at: window.get("resets_at").and_then(timestamp),
            });
        }
    }
    let balance = Balance {
        included,
        allowance,
        purchased,
        period,
        windows,
    };
    if balance.is_empty() {
        return Err(BalanceError::Unavailable(
            "the provider stated no balance and no quota window for this account".into(),
        ));
    }
    Ok(balance)
}

/// Read a `/api/usage?range=…` body's totals.
///
/// The provider's own statistics, kept apart from this application's measured usage: one is what the
/// provider counted, the other is what this application booked, and a status surface shows both rather
/// than pretending they are the same number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Usage {
    pub range: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    /// The provider's own cost figure in US dollars, as text.
    pub usage_usd: Option<String>,
}

/// Read a `/api/usage` body.
pub fn parse_usage(value: &Value) -> Result<Usage, BalanceError> {
    let Some(totals) = value.get("totals") else {
        return Err(BalanceError::Malformed(
            "no totals in the usage answer".into(),
        ));
    };
    Ok(Usage {
        range: value
            .get("range")
            .and_then(|range| range.as_str())
            .unwrap_or_default()
            .to_string(),
        requests: totals
            .get("request_count")
            .and_then(|count| count.as_u64())
            .unwrap_or(0),
        input_tokens: totals
            .get("input_tokens")
            .and_then(|tokens| tokens.as_u64())
            .unwrap_or(0),
        cached_input_tokens: totals
            .get("cached_input_tokens")
            .and_then(|tokens| tokens.as_u64())
            .unwrap_or(0),
        output_tokens: totals
            .get("output_tokens")
            .and_then(|tokens| tokens.as_u64())
            .unwrap_or(0),
        usage_usd: totals.get("usage_usd").and_then(number_text),
    })
}

/// A JSON number as text, keeping the provider's own value.
fn number_text(value: &Value) -> Option<String> {
    match value {
        Value::Number(number) => Some(number.to_string()),
        Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
        _ => None,
    }
}

/// A remaining percentage as hundredths of a percent.
fn percent_of(value: &Value) -> Option<u16> {
    let percent = value.as_u64()?;
    u16::try_from(percent.checked_mul(100)?)
        .ok()
        .filter(|basis_points| *basis_points <= 10_000)
}

/// An RFC 3339 timestamp as Unix seconds.
fn timestamp(value: &Value) -> Option<i64> {
    let text = value.as_str()?;
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|instant| instant.timestamp())
}

#[cfg(test)]
mod tests;
