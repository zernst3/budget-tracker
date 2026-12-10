//! Per-account values from a priced snapshot, their basis labels, and the
//! label-to-account rule (`ORCH-NEW-PATH-TESTS-1`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use chrono::Utc;
use rust_decimal::Decimal;

use super::{
    AccountValue, AccountValueBasis, SP500_PROXY_SOURCE, account_for_label, account_values,
};
use crate::account::Account;
use crate::enums::AccountType;
use crate::ids::{AccountId, PositionId, UserId};
use crate::money::Money;
use crate::portfolio::{
    CashBalance, NetWorth, PortfolioSnapshot, Position, PriceProvenance, PriceQuote,
    PricedPosition, ShareProvenance, Ticker,
};

fn priced(
    label: &str,
    sym: &str,
    value_cents: Option<i64>,
    source: Option<&str>,
) -> PricedPosition {
    let now = Utc::now();
    let quote = source.map(|s| PriceQuote {
        price: Money::from_minor(value_cents.unwrap_or(0)),
        provenance: if s == "manual" {
            PriceProvenance::Manual
        } else {
            PriceProvenance::Market {
                source: s.to_owned(),
            }
        },
        as_of: now,
        daily_change: None,
        daily_change_pct: None,
    });
    PricedPosition {
        position: Position {
            id: PositionId::generate(),
            user_id: UserId::generate(),
            ticker: Ticker::try_new(sym).unwrap(),
            account_label: label.to_owned(),
            account_type: AccountType::Investment,
            shares: Decimal::ONE,
            cost_basis: None,
            drip_enabled: false,
            baseline_as_of: now,
            created_at: now,
            updated_at: now,
        },
        quote,
        market_value: value_cents.map(Money::from_minor),
        share_provenance: ShareProvenance::Uploaded,
    }
}

fn snapshot(positions: Vec<PricedPosition>, cash: Vec<CashBalance>) -> PortfolioSnapshot {
    PortfolioSnapshot {
        user_id: UserId::generate(),
        positions,
        cash_balances: cash,
        buffer_total: Money::ZERO,
        net_worth: NetWorth {
            total_cash: Money::ZERO,
            total_positions: Money::ZERO,
            liabilities: Money::ZERO,
            total: Money::ZERO,
        },
        total_invested: Money::ZERO,
        captured_at: Utc::now(),
        news: Vec::new(),
        market_news: Vec::new(),
        goals: None,
        review_kind: crate::portfolio::ReviewKind::Recommendations,
    }
}

fn cash(label: &str, cents: i64) -> CashBalance {
    CashBalance {
        account_label: label.to_owned(),
        balance: Money::from_minor(cents),
        reserved: false,
    }
}

#[test]
fn holdings_and_cash_of_one_label_add_up() {
    let snap = snapshot(
        vec![
            priced("Brokerage ••••1111", "VTI", Some(100_000), Some("finnhub")),
            priced("Brokerage ••••1111", "VXUS", Some(50_000), Some("plaid")),
        ],
        vec![
            cash("Brokerage ••••1111", 2_500),
            cash("Checking ••••2222", 300_000),
        ],
    );
    assert_eq!(
        account_values(&snap),
        vec![
            AccountValue {
                account_label: "Brokerage ••••1111".to_owned(),
                value: Money::from_minor(152_500),
                basis: AccountValueBasis::Reported,
            },
            AccountValue {
                account_label: "Checking ••••2222".to_owned(),
                value: Money::from_minor(300_000),
                basis: AccountValueBasis::Reported,
            },
        ]
    );
}

#[test]
fn a_proxy_or_manual_price_or_drip_shares_make_the_value_estimated() {
    for source in [SP500_PROXY_SOURCE, "manual"] {
        let snap = snapshot(
            vec![
                priced("401k", "VTI", Some(100_000), Some("finnhub")),
                priced("401k", "CITFUND", Some(40_000), Some(source)),
            ],
            vec![],
        );
        assert_eq!(account_values(&snap)[0].basis, AccountValueBasis::Estimated);
    }
    let mut drip = priced("Roth", "VTI", Some(100_000), Some("finnhub"));
    drip.share_provenance = ShareProvenance::DripEstimated {
        events_applied: 1,
        baseline_as_of: Utc::now(),
    };
    assert_eq!(
        account_values(&snapshot(vec![drip], vec![]))[0].basis,
        AccountValueBasis::Estimated
    );
}

#[test]
fn an_unpriced_holding_is_left_out_and_marks_the_value_partial() {
    let snap = snapshot(
        vec![
            priced("401k", "CITFUND", Some(40_000), Some(SP500_PROXY_SOURCE)),
            priced("401k", "NOPRICE", None, None),
        ],
        vec![],
    );
    let v = &account_values(&snap)[0];
    assert_eq!(v.value, Money::from_minor(40_000));
    assert_eq!(
        v.basis,
        AccountValueBasis::Partial,
        "partial outranks estimated"
    );
}

#[test]
fn an_account_with_nothing_priced_and_no_cash_is_not_recorded() {
    // Its value is unknown; a stored 0.00 would read as a real value later.
    let snap = snapshot(
        vec![
            priced("401k", "NOPRICE", None, None),
            priced("Brokerage", "VTI", Some(10_000), Some("finnhub")),
        ],
        vec![cash("Cash only", 2_500)],
    );
    let labels: Vec<String> = account_values(&snap)
        .into_iter()
        .map(|v| v.account_label)
        .collect();
    assert_eq!(labels, vec!["Brokerage".to_owned(), "Cash only".to_owned()]);
}

fn account(name: &str, institution: Option<&str>, mask: Option<&str>) -> Account {
    Account {
        id: AccountId::generate(),
        user_id: UserId::generate(),
        name: name.to_owned(),
        account_type: AccountType::Investment,
        plaid_account_id: None,
        plaid_item_id: None,
        institution_name: institution.map(str::to_owned),
        account_mask: mask.map(str::to_owned),
    }
}

#[test]
fn a_label_resolves_by_exact_name_first() {
    let accounts = vec![
        account(
            "Example Brokerage ••••1234",
            Some("Example Brokerage"),
            Some("1234"),
        ),
        account("Other", None, None),
    ];
    let found = account_for_label("Example Brokerage ••••1234", &accounts).unwrap();
    assert_eq!(found.id, accounts[0].id);
}

#[test]
fn a_label_resolves_by_institution_and_a_matching_mask() {
    // A CSV label with a 3-digit mask against Plaid's last 4.
    let accounts = vec![account(
        "Example Brokerage ••••0166",
        Some("Example Brokerage"),
        Some("0166"),
    )];
    let found = account_for_label("Example Brokerage ••••166", &accounts).unwrap();
    assert_eq!(found.id, accounts[0].id);
    // Same mask at another institution: no match.
    assert!(account_for_label("Another Bank ••••166", &accounts).is_none());
}

#[test]
fn an_ambiguous_or_unknown_label_resolves_to_nothing() {
    let accounts = vec![
        account("A", Some("Example Brokerage"), Some("0166")),
        account("B", Some("Example Brokerage"), Some("1166")),
    ];
    assert!(account_for_label("Example Brokerage ••••166", &accounts).is_none());
    assert!(account_for_label("Workplace 401(k)", &accounts).is_none());
    assert!(account_for_label("Workplace 401(k)", &[]).is_none());
}
