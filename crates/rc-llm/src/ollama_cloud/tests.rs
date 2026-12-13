//! Ollama Cloud reading tests: the two documented shapes, and what is refused.
//!
//! Nothing here talks to the service. The point is that the parser reads exactly what the provider
//! documents and never turns money into a percentage or a missing reading into a zero.

use super::*;
use serde_json::json;

/// The current documented shape: a monetary balance and an allowance for the period.
const MONEY: &str = r#"{
  "included": {
    "balance_usd": 72.5,
    "allowance_usd": 100,
    "period": {"from": "2026-09-15T09:30:00Z", "until": "2026-10-15T09:30:00Z"}
  },
  "purchased": {"balance_usd": 25}
}"#;

/// The documented legacy shape: percent windows with their own reset times.
const WINDOWS: &str = r#"{
  "included": {
    "session": {"remaining_percent": 75, "resets_at": "2026-10-01T07:00:00Z"},
    "weekly": {"remaining_percent": 40, "resets_at": "2026-10-05T00:00:00Z"}
  },
  "purchased": {"balance_usd": 25}
}"#;

#[test]
fn a_monetary_plan_is_quoted_in_dollars_and_never_becomes_a_percentage() {
    let value: Value = serde_json::from_str(MONEY).unwrap();
    let balance = parse_balance(&value).unwrap();
    assert_eq!(
        balance.included,
        Some(Money {
            currency: "USD",
            amount: "72.5".into()
        })
    );
    assert_eq!(
        balance.allowance,
        Some(Money {
            currency: "USD",
            amount: "100".into()
        })
    );
    assert_eq!(
        balance.purchased,
        Some(Money {
            currency: "USD",
            amount: "25".into()
        })
    );
    // The included and purchased balances stay separate: the provider did not state their sum.
    assert!(balance.windows.is_empty());
    // No snapshot exists, because a balance is not a share of anything.
    assert_eq!(balance.snapshot(), None);
    let report = balance.report("ollama-cloud", 1_000, None);
    assert_eq!(
        report.credit.as_ref().unwrap().balance.as_deref(),
        Some("72.5 USD")
    );
    assert_eq!(report.snapshot(1_000), None);
    assert!(report.is_available());
}

#[test]
fn a_percent_window_is_a_share_the_executor_may_act_on() {
    let value: Value = serde_json::from_str(WINDOWS).unwrap();
    let balance = parse_balance(&value).unwrap();
    assert_eq!(balance.windows.len(), 2);
    assert_eq!(balance.windows[0].label, "session");
    assert_eq!(balance.windows[0].remaining_basis_points, 7_500);
    assert_eq!(balance.windows[1].label, "weekly");
    assert_eq!(balance.windows[1].remaining_basis_points, 4_000);
    // The stricter window governs, exactly as the neutral contract requires.
    let snapshot = balance.snapshot().expect("a stated share");
    assert_eq!(snapshot.remaining_basis_points(), Some(4_000));
    assert!(snapshot.reset_at.is_some());
    let report = balance.report("ollama-cloud", 1_000, None);
    assert_eq!(report.windows.len(), 2);
    assert_eq!(
        report
            .strictest()
            .map(|window| window.remaining_basis_points),
        Some(4_000)
    );
}

#[test]
fn an_empty_balance_is_unavailable_rather_than_zero() {
    let value = json!({"included": {}, "purchased": {}});
    let error = parse_balance(&value).unwrap_err();
    assert!(matches!(error, BalanceError::Unavailable(_)), "{error:?}");
    assert!(error.reason().starts_with("ollama.balance.unavailable"));
    // A body that is not an object at all is malformed, which is a different fact.
    let error = parse_balance(&json!("nope")).unwrap_err();
    assert!(matches!(error, BalanceError::Malformed(_)));
}

#[test]
fn a_window_without_a_usable_percentage_is_refused_instead_of_dropped() {
    // Losing a stated limit silently would be worse than reporting that the answer was unreadable.
    let value = json!({"included": {"session": {"resets_at": "2026-10-01T07:00:00Z"}}});
    let error = parse_balance(&value).unwrap_err();
    assert!(
        matches!(error, BalanceError::Malformed(ref detail) if detail.contains("session")),
        "{error:?}"
    );
    // A percentage outside 0..=100 is not clamped into a plausible one.
    let value = json!({"included": {"weekly": {"remaining_percent": 140}}});
    assert!(parse_balance(&value).is_err());
}

#[test]
fn an_exhausted_balance_is_a_provider_stated_exhaustion() {
    let value = json!({"included": {"balance_usd": 0, "allowance_usd": 100}});
    let balance = parse_balance(&value).unwrap();
    let report = balance.report("ollama-cloud", 1_000, None);
    assert!(report.is_exhausted());
    // The exhausted reading reaches the executor's threshold without inventing a share: the snapshot
    // says "no ordinary usage" and carries no percentage at all.
    let snapshot = report
        .snapshot(1_000)
        .expect("the provider stated exhaustion");
    assert!(snapshot.is_exhausted());
    assert_eq!(snapshot.remaining_basis_points(), None);
    assert!(matches!(
        report.exhaustion,
        Exhaustion::Reached {
            kind: ExhaustionKind::CreditsDepleted
        }
    ));
}

#[test]
fn the_provider_usage_answer_is_kept_apart_from_this_applications_own_booking() {
    let value = json!({
        "range": "24h",
        "totals": {
            "request_count": 15,
            "usage_usd": 0.01718,
            "input_tokens": 106000,
            "cached_input_tokens": 46000,
            "output_tokens": 13600
        }
    });
    let usage = parse_usage(&value).unwrap();
    assert_eq!(usage.range, "24h");
    assert_eq!(usage.requests, 15);
    assert_eq!(usage.input_tokens, 106_000);
    assert_eq!(usage.cached_input_tokens, 46_000);
    assert_eq!(usage.output_tokens, 13_600);
    assert_eq!(usage.usage_usd.as_deref(), Some("0.01718"));
    // An answer without totals is refused rather than reported as zero usage.
    assert!(parse_usage(&json!({"range": "24h"})).is_err());
}
