//! Trailing cash flow: the window, the income rule ("never counted ahead of
//! cash") and the spending exclusions (`ORCH-NEW-PATH-TESTS-1`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;

use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;

use super::{
    LedgerMonth, TrailingWindow, YearMonth, counts_as_actual_spending, counts_as_posted_income,
    trailing_cash_flow, trailing_window,
};
use crate::enums::{IncomeKind, TransactionSource, TransactionStatus};
use crate::ids::{CategoryId, MonthId, TransactionId, UserId};
use crate::money::Money;
use crate::transaction::Transaction;

fn ym(year: i32, month: u32) -> YearMonth {
    YearMonth { year, month }
}

/// A settled, categorized expense of `cents` (negative = outflow).
fn expense(cents: i64) -> Transaction {
    let now = Utc::now();
    Transaction {
        id: TransactionId::generate(),
        user_id: UserId::generate(),
        month_id: MonthId::generate(),
        category_id: Some(CategoryId::generate()),
        account_id: None,
        date: NaiveDate::from_ymd_opt(2026, 6, 15).unwrap(),
        amount: Money::from_minor(cents),
        description: "row".to_owned(),
        source: TransactionSource::Manual,
        plaid_transaction_id: None,
        status: TransactionStatus::Settled,
        income_kind: None,
        is_rollover: false,
        is_fund_draw: false,
        is_carryover_correction: false,
        split_parent_id: None,
        held_label: None,
        local_name: None,
        matched_transaction_id: None,
        comment: None,
        is_transfer: false,
        plaid_category: None,
        created_at: now,
        updated_at: now,
    }
}

/// A settled income row of `cents`.
fn income(cents: i64) -> Transaction {
    let mut t = expense(cents);
    t.category_id = None;
    t.income_kind = Some(IncomeKind::Budgeted);
    t
}

#[test]
fn the_window_is_the_twelve_complete_months_before_today() {
    let w = trailing_window(ym(2026, 12));
    assert_eq!(w.first, ym(2025, 12));
    assert_eq!(w.last, ym(2026, 11));
    let jan = trailing_window(ym(2027, 1));
    assert_eq!(jan.first, ym(2026, 1));
    assert_eq!(jan.last, ym(2026, 12));
    assert!(!w.contains(ym(2026, 12)), "the current month is unfinished");
    assert!(!w.contains(ym(2025, 11)));
}

#[test]
fn only_posted_classified_income_counts() {
    assert!(counts_as_posted_income(&income(500_000)));

    let mut pending = income(500_000);
    pending.status = TransactionStatus::Pending;
    assert!(
        !counts_as_posted_income(&pending),
        "a pending deposit has not posted"
    );

    let mut expected = income(500_000);
    expected.status = TransactionStatus::Expected;
    assert!(
        !counts_as_posted_income(&expected),
        "an expected paycheck is not cash"
    );

    let mut held = income(150_000);
    held.held_label = Some("Security deposit".to_owned());
    held.is_transfer = true;
    assert!(!counts_as_posted_income(&held), "held money is not income");

    let mut unclassified = income(500_000);
    unclassified.income_kind = None;
    assert!(!counts_as_posted_income(&unclassified));
}

#[test]
fn spending_excludes_transfers_draws_carryover_held_and_buffer_financed() {
    let none = BTreeSet::new();
    assert!(counts_as_actual_spending(&expense(-5_000), &none));

    let mut transfer = expense(-5_000);
    transfer.is_transfer = true;
    assert!(!counts_as_actual_spending(&transfer, &none));

    let mut draw = expense(-5_000);
    draw.is_fund_draw = true;
    assert!(!counts_as_actual_spending(&draw, &none));

    let mut rollover = expense(-5_000);
    rollover.is_rollover = true;
    assert!(!counts_as_actual_spending(&rollover, &none));

    let mut pending = expense(-5_000);
    pending.status = TransactionStatus::Pending;
    assert!(!counts_as_actual_spending(&pending, &none));

    let financed = expense(-200_000);
    let ids: BTreeSet<TransactionId> = [financed.id].into_iter().collect();
    assert!(!counts_as_actual_spending(&financed, &ids));

    let mut mystery_deposit = expense(30_000);
    mystery_deposit.category_id = None;
    assert!(
        !counts_as_actual_spending(&mystery_deposit, &none),
        "an unclassified inflow is neither a refund nor income yet"
    );
    let refund = expense(2_000);
    assert!(
        counts_as_actual_spending(&refund, &none),
        "a categorized refund nets"
    );
}

#[test]
fn averages_divide_by_the_months_the_ledger_has() {
    let window = trailing_window(ym(2026, 12));
    let ledger = vec![
        LedgerMonth {
            month: ym(2026, 10),
            transactions: vec![income(600_000), expense(-400_000), expense(10_000)],
        },
        LedgerMonth {
            month: ym(2026, 11),
            transactions: vec![income(600_000), expense(-350_000)],
        },
        // The current month: outside the window, ignored.
        LedgerMonth {
            month: ym(2026, 12),
            transactions: vec![income(999_999), expense(-999_999)],
        },
    ];
    let cf = trailing_cash_flow(&ledger, window, &BTreeSet::new());
    assert_eq!(cf.months_observed, 2);
    assert_eq!(cf.total_income, Money::from_minor(1_200_000));
    // 4000 - 100 refund + 3500 = 7400.
    assert_eq!(cf.total_spending, Money::from_minor(740_000));
    assert_eq!(cf.avg_monthly_income, Some(Money::from_minor(600_000)));
    assert_eq!(cf.avg_monthly_spending, Some(Money::from_minor(370_000)));
    // (12000 - 7400) / 12000 = 0.38333 -> 0.3833.
    assert_eq!(cf.savings_rate, Some(Decimal::new(3833, 4)));
}

#[test]
fn no_months_and_no_income_report_nothing_rather_than_zero() {
    let window = TrailingWindow {
        first: ym(2025, 12),
        last: ym(2026, 11),
    };
    let empty = trailing_cash_flow(&[], window, &BTreeSet::new());
    assert_eq!(empty.months_observed, 0);
    assert_eq!(empty.avg_monthly_income, None);
    assert_eq!(empty.avg_monthly_spending, None);
    assert_eq!(empty.savings_rate, None);

    let spend_only = trailing_cash_flow(
        &[LedgerMonth {
            month: ym(2026, 5),
            transactions: vec![expense(-10_000)],
        }],
        window,
        &BTreeSet::new(),
    );
    assert_eq!(spend_only.savings_rate, None, "no income to divide by");
    assert_eq!(
        spend_only.avg_monthly_spending,
        Some(Money::from_minor(10_000))
    );
}
