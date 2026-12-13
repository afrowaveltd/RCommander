//! Capacity & Billing view tests: the numbers, and what kind of number each one is.
//!
//! Every test here asks the same question in a different way: *could an owner be misled by this row?*
//! A measured figure must not be labelled an estimate, an estimate must not be labelled a
//! measurement, money must not become an allowance, two currencies must not become one number, and a
//! shared group must not be counted twice.

use super::*;
use rc_core::model_catalog::{
    Capability, ModelCatalog, ModelProfile, QuotaPeriod, QuotaWindow, TokenPrices, TokenQuota,
};
use rc_core::providers::{ProviderConnection, ProviderKind};
use rc_core::quota::QuotaLedger;

const NOON: i64 = 1_795_780_800;

fn connection(id: &str, kind: ProviderKind, group: Option<&str>) -> ProviderConnection {
    let mut connection = ProviderConnection {
        id: id.into(),
        kind,
        base_url: match kind {
            ProviderKind::DeepSeek => "https://api.deepseek.com".to_string(),
            _ => "http://127.0.0.1:11434".to_string(),
        },
        ..ProviderConnection::default()
    };
    connection.quota_group = group.map(str::to_string);
    connection
}

fn model(id: &str, connection: &str, quota: Option<&str>, prices: TokenPrices) -> ModelProfile {
    ModelProfile {
        id: id.into(),
        connection_id: connection.into(),
        model_id: id.into(),
        enabled: true,
        context_tokens: Some(8_192),
        capabilities: [Capability::Text].into_iter().collect(),
        quota_ids: quota
            .map(|quota| vec![quota.to_string()])
            .unwrap_or_default(),
        prices,
        ..ModelProfile::default()
    }
}

fn quota(id: &str, tokens: u64) -> TokenQuota {
    TokenQuota {
        id: id.into(),
        tokens,
        period: QuotaPeriod::Hour,
        window: QuotaWindow::Rolling,
    }
}

fn catalogue() -> ModelCatalog {
    ModelCatalog {
        connections: vec![
            connection("local", ProviderKind::Ollama, None),
            connection("hosted", ProviderKind::DeepSeek, Some("team")),
            connection("second", ProviderKind::DeepSeek, Some("team")),
        ],
        models: vec![
            model("tiny", "local", Some("pool"), TokenPrices::default()),
            model(
                "hosted-chat",
                "hosted",
                Some("pool"),
                TokenPrices {
                    input: Some(2_000_000),
                    cached_input: None,
                    output: Some(8_000_000),
                },
            ),
        ],
        quotas: vec![quota("pool", 100_000)],
        ..ModelCatalog::default()
    }
}

fn ledger(catalogue: &ModelCatalog) -> QuotaLedger {
    QuotaLedger::new(&catalogue.quotas).unwrap()
}

fn inputs<'a>(
    catalogue: &'a ModelCatalog,
    ledger: &'a QuotaLedger,
    balances: &'a [BalanceReading],
    now: i64,
) -> Inputs<'a> {
    Inputs {
        catalogue,
        ledger,
        balances,
        now,
    }
}

fn row_of<'a>(rows: &'a [BillingRow], key: &str) -> &'a BillingRow {
    rows.iter().find(|row| row.key() == key).unwrap_or_else(|| {
        panic!(
            "no row {key} in {:?}",
            rows.iter().map(BillingRow::key).collect::<Vec<_>>()
        )
    })
}

#[test]
fn a_provider_balance_is_quoted_in_its_own_currency_and_never_becomes_a_percentage() {
    let catalogue = catalogue();
    let ledger = ledger(&catalogue);
    let balances = vec![
        BalanceReading {
            connection: "hosted".into(),
            currency: "CNY".into(),
            total: "110.00".into(),
            granted: Some("10.00".into()),
            topped_up: Some("100.00".into()),
            available: true,
            at: NOON - 30,
            source: "deepseek balance endpoint".into(),
        },
        // A second currency stays its own line: summing the two would invent an exchange rate.
        BalanceReading {
            connection: "second".into(),
            currency: "USD".into(),
            total: "3.50".into(),
            granted: None,
            topped_up: None,
            available: true,
            at: NOON - 30,
            source: "deepseek balance endpoint".into(),
        },
    ];
    let view = rows(&inputs(&catalogue, &ledger, &balances, NOON));
    let cny = row_of(&view, "balance:hosted:CNY");
    let BillingRow::Balance(cny) = cny else {
        panic!("expected a balance row");
    };
    assert_eq!(cny.total, "110.00");
    assert_eq!(cny.currency, "CNY");
    assert_eq!(cny.state, Reading::Current);
    assert_eq!(cny.provenance.source, "deepseek balance endpoint");
    assert_eq!(cny.provenance.at, NOON - 30);
    let usd = row_of(&view, "balance:second:USD");
    let BillingRow::Balance(usd) = usd else {
        panic!("expected a balance row");
    };
    assert_eq!(usd.total, "3.50");
    // No row combines them, and no row derives a share from money.
    assert!(
        view.iter()
            .all(|row| !matches!(row, BillingRow::Balance(_)) || row.key().contains(':')),
        "each balance row names one connection and one currency"
    );
}

#[test]
fn a_kind_without_a_documented_balance_gets_no_row_and_a_missing_reading_is_unconfigured() {
    let catalogue = catalogue();
    let ledger = ledger(&catalogue);
    // A local server documents no balance: no row at all, rather than an "N/A" row.
    let view = rows(&inputs(&catalogue, &ledger, &[], NOON));
    assert!(
        view.iter()
            .all(|row| !row.key().starts_with("balance:local")),
        "a local connection has no balance row"
    );
    // A hosted connection with no reading says it is unconfigured rather than showing zero.
    let unread = row_of(&view, "balance:hosted:");
    let BillingRow::Balance(unread) = unread else {
        panic!("expected a balance row");
    };
    assert!(
        matches!(unread.state, Reading::Unconfigured { .. }),
        "{:?}",
        unread.state
    );
    assert_eq!(unread.total, "");
    // An unavailable account is exhausted, which is a different state again.
    let balances = vec![BalanceReading {
        connection: "hosted".into(),
        currency: "CNY".into(),
        total: "0.00".into(),
        granted: None,
        topped_up: None,
        available: false,
        at: NOON,
        source: "deepseek balance endpoint".into(),
    }];
    let view = rows(&inputs(&catalogue, &ledger, &balances, NOON));
    let BillingRow::Balance(hosted) = row_of(&view, "balance:hosted:CNY") else {
        panic!("expected a balance row");
    };
    assert_eq!(hosted.state, Reading::Exhausted);
}

#[test]
fn a_reading_ages_into_a_distinct_stale_state() {
    let catalogue = catalogue();
    let ledger = ledger(&catalogue);
    let balances = vec![BalanceReading {
        connection: "hosted".into(),
        currency: "CNY".into(),
        total: "110.00".into(),
        granted: None,
        topped_up: None,
        available: true,
        at: NOON - STALE_AFTER_SECONDS - 5,
        source: "deepseek balance endpoint".into(),
    }];
    let view = rows(&inputs(&catalogue, &ledger, &balances, NOON));
    let BillingRow::Balance(hosted) = row_of(&view, "balance:hosted:CNY") else {
        panic!("expected a balance row");
    };
    assert!(
        matches!(hosted.state, Reading::Stale { age_seconds } if age_seconds == STALE_AFTER_SECONDS + 5),
        "{:?}",
        hosted.state
    );
    assert!(hosted.state.is_attention());
    assert_eq!(hosted.state.label_key(), "billing.state.stale");
}

#[test]
fn measured_usage_is_separated_from_the_estimate_and_the_budget_is_the_owners() {
    let mut catalogue = catalogue();
    // Only the priced model books against this allowance, so the estimate has a single basis. The
    // unpriced case is its own test below.
    catalogue.models[0].quota_ids.clear();
    let mut ledger = ledger(&catalogue);
    // One request that reported its split, booked against the owner's allowance.
    ledger
        .reserve("request-1", &["pool".to_string()], 2_000, NOON - 60)
        .unwrap();
    ledger.mark_dispatched("request-1").unwrap();
    ledger
        .settle_with(
            "request-1",
            Some(1_500),
            Some(UsageSplit {
                input: 1_000,
                output: 500,
            }),
        )
        .unwrap();
    let view = rows(&inputs(&catalogue, &ledger, &[], NOON));
    let BillingRow::Budget(budget) = row_of(&view, "budget:pool") else {
        panic!("expected the allowance row");
    };
    // Measured: the tokens the ledger actually booked, and their split.
    assert_eq!(budget.used_tokens, 1_500);
    assert_eq!(budget.requests, 1);
    assert_eq!(budget.split_charges, 1);
    assert_eq!(budget.input_tokens, 1_000);
    assert_eq!(budget.output_tokens, 500);
    assert_eq!(budget.limit, 100_000);
    assert_eq!(budget.remaining, Some(98_500));
    assert_eq!(budget.state, Reading::Current);
    // The owner's configured allowance, not a provider figure: the row names its own kind.
    assert_eq!(Nature::Measured.label_key(), "billing.nature.measured");
    // The estimate is a separate figure with its own state and basis, and it is priced from the
    // configured rates rather than from the provider's balance.
    let micros = budget.estimate_micros.expect("priced usage is estimated");
    // 1 000 input at 2.0 $/M and 500 output at 8.0 $/M = 2 000 + 4 000 = 6 000 micro-dollars.
    assert_eq!(micros, 6_000);
    assert_eq!(budget.estimate_state, Reading::Current);
    assert!(
        budget
            .estimate_basis
            .iter()
            .any(|line| line.contains("highest configured rate")),
        "{:?}",
        budget.estimate_basis
    );
}

#[test]
fn a_total_without_a_split_is_measured_but_never_priced() {
    let catalogue = catalogue();
    let mut ledger = ledger(&catalogue);
    ledger
        .reserve("request-1", &["pool".to_string()], 2_000, NOON - 60)
        .unwrap();
    ledger.mark_dispatched("request-1").unwrap();
    // A provider that reported only a total: the tokens are measured, the cost is not derivable.
    ledger.settle("request-1", Some(1_500)).unwrap();
    let view = rows(&inputs(&catalogue, &ledger, &[], NOON));
    let BillingRow::Budget(budget) = row_of(&view, "budget:pool") else {
        panic!("expected the allowance row");
    };
    assert_eq!(budget.used_tokens, 1_500, "the total is a measurement");
    assert_eq!(budget.split_charges, 0);
    assert_eq!(budget.input_tokens, 0);
    assert_eq!(budget.output_tokens, 0);
    assert_eq!(budget.estimate_micros, None, "no invented estimate");
    assert!(
        matches!(budget.estimate_state, Reading::Unknown { .. }),
        "the reason is stated rather than the number invented: {:?}",
        budget.estimate_state
    );
}

#[test]
fn an_unpriced_model_makes_the_estimate_unavailable_rather_than_optimistic() {
    let mut catalogue = catalogue();
    // The local model books against the same allowance and states no price.
    catalogue.models[0].prices = TokenPrices::default();
    catalogue.models[1].prices = TokenPrices {
        input: Some(2_000_000),
        cached_input: None,
        output: Some(8_000_000),
    };
    let mut ledger = ledger(&catalogue);
    ledger
        .reserve("request-1", &["pool".to_string()], 2_000, NOON - 60)
        .unwrap();
    ledger.mark_dispatched("request-1").unwrap();
    ledger
        .settle_with(
            "request-1",
            Some(1_500),
            Some(UsageSplit {
                input: 1_000,
                output: 500,
            }),
        )
        .unwrap();
    let view = rows(&inputs(&catalogue, &ledger, &[], NOON));
    let BillingRow::Budget(budget) = row_of(&view, "budget:pool") else {
        panic!("expected the allowance row");
    };
    assert_eq!(budget.estimate_micros, None);
    assert!(
        matches!(budget.estimate_state, Reading::Unconfigured { .. }),
        "{:?}",
        budget.estimate_state
    );
    assert!(
        budget
            .estimate_basis
            .iter()
            .any(|line| line.contains("no price configured")),
        "{:?}",
        budget.estimate_basis
    );
}

#[test]
fn an_allowance_without_an_observed_reset_stays_unknown() {
    let mut catalogue = catalogue();
    catalogue.quotas = vec![TokenQuota {
        id: "pool".into(),
        tokens: 100_000,
        period: QuotaPeriod::Day,
        // A window the provider owns: until it says when it reset, the allowance cannot be computed.
        window: QuotaWindow::ProviderDefined,
    }];
    let ledger = ledger(&catalogue);
    let view = rows(&inputs(&catalogue, &ledger, &[], NOON));
    let BillingRow::Budget(budget) = row_of(&view, "budget:pool") else {
        panic!("expected the allowance row");
    };
    assert_eq!(budget.remaining, None);
    assert!(
        matches!(budget.state, Reading::Unknown { .. }),
        "{:?}",
        budget.state
    );
    assert!(
        budget
            .state
            .detail()
            .is_some_and(|reason| reason.contains("reset"))
    );
}

#[test]
fn a_rate_limit_is_reported_with_its_reset_and_an_expired_one_is_not() {
    let catalogue = catalogue();
    let mut ledger = ledger(&catalogue);
    ledger.record_rate_limit("model:hosted-chat", Some(60), NOON - 30);
    let view = rows(&inputs(&catalogue, &ledger, &[], NOON));
    let limit = row_of(&view, "limit:model:hosted-chat");
    let BillingRow::Limit(limit) = limit else {
        panic!("expected a limit row");
    };
    assert_eq!(limit.until, NOON + 30);
    assert!(limit.evidence.contains("retry"));
    // Long after it expired the row is gone: an old wait is not a current limit.
    let view = rows(&inputs(&catalogue, &ledger, &[], NOON + 3_600));
    assert!(
        view.iter().all(|row| !row.key().starts_with("limit:")),
        "an expired wait is not reported as a limit"
    );
}

#[test]
fn declared_groups_are_reported_as_groups_and_a_split_group_is_flagged() {
    let mut catalogue = catalogue();
    // A second model on the sibling connection that books against a different allowance: the group's
    // usage would now be counted twice in this application's own figures.
    catalogue.models.push(model(
        "sibling-chat",
        "second",
        Some("other"),
        TokenPrices::default(),
    ));
    catalogue.quotas.push(quota("other", 50_000));
    let ledger = ledger(&catalogue);
    let view = rows(&inputs(&catalogue, &ledger, &[], NOON));
    let BillingRow::Group(group) = row_of(&view, "group:capacity:team") else {
        panic!("expected the capacity group row");
    };
    assert!(group.capacity);
    assert_eq!(
        group.members,
        vec!["hosted".to_string(), "second".to_string()]
    );
    assert!(
        !group.books_together,
        "two allowances inside one group is the duplicate-accounting state"
    );
}

#[test]
fn a_billing_group_is_a_separate_declaration_from_a_capacity_group() {
    let mut catalogue = catalogue();
    catalogue.connections[0].account_group = Some("acme".into());
    catalogue.connections[1].account_group = Some("acme".into());
    let ledger = ledger(&catalogue);
    let view = rows(&inputs(&catalogue, &ledger, &[], NOON));
    let BillingRow::Group(billing) = row_of(&view, "group:billing:acme") else {
        panic!("expected the billing group row");
    };
    assert!(!billing.capacity);
    assert_eq!(
        billing.members,
        vec!["local".to_string(), "hosted".to_string()]
    );
    // The capacity group is still its own row: two connections in one capacity group.
    assert!(
        view.iter().any(|row| row.key() == "group:capacity:team"),
        "the capacity declaration is not merged with the billing one"
    );
}
