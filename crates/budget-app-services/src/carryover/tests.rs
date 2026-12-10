//! `row_net_contribution` mirrors `MonthLifecycleService::month_net_for` row by row
//! (`BUDGET-ROLLOVER-INTEGRITY-1`, `ORCH-NEW-PATH-TESTS-1`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use chrono::{NaiveDate, Utc};

use budget_domain::enums::{IncomeKind, TransactionSource, TransactionStatus};
use budget_domain::ids::{CategoryId, MonthId, TransactionId, UserId};
use budget_domain::money::Money;
use budget_domain::transaction::Transaction;

use super::row_net_contribution;

fn row(amount: i64, status: TransactionStatus, date: NaiveDate) -> Transaction {
    let now = Utc::now();
    Transaction {
        id: TransactionId::generate(),
        user_id: UserId::generate(),
        month_id: MonthId::generate(),
        category_id: Some(CategoryId::generate()),
        account_id: None,
        date,
        amount: Money::from_minor(amount),
        description: "row".to_owned(),
        source: TransactionSource::Manual,
        plaid_transaction_id: None,
        status,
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

fn mid_march() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 3, 16).unwrap()
}

#[test]
fn spending_counts_whether_settled_pending_or_expected() {
    for status in [
        TransactionStatus::Settled,
        TransactionStatus::Pending,
        TransactionStatus::Expected,
    ] {
        let t = row(-2_500, status, mid_march());
        assert_eq!(
            row_net_contribution(&t, 2026, 3, false),
            Money::from_minor(-2_500)
        );
    }
}

#[test]
fn transfers_fund_draws_matched_placeholders_and_spread_rows_count_zero() {
    let mut transfer = row(-8_000, TransactionStatus::Settled, mid_march());
    transfer.is_transfer = true;
    let mut draw = row(-8_000, TransactionStatus::Settled, mid_march());
    draw.is_fund_draw = true;
    let mut matched = row(-8_000, TransactionStatus::Expected, mid_march());
    matched.matched_transaction_id = Some(TransactionId::generate());
    let spread = row(-8_000, TransactionStatus::Settled, mid_march());

    assert_eq!(row_net_contribution(&transfer, 2026, 3, false), Money::ZERO);
    assert_eq!(row_net_contribution(&draw, 2026, 3, false), Money::ZERO);
    assert_eq!(row_net_contribution(&matched, 2026, 3, false), Money::ZERO);
    assert_eq!(row_net_contribution(&spread, 2026, 3, true), Money::ZERO);
}

#[test]
fn income_counts_only_once_settled() {
    let mut settled = row(12_000, TransactionStatus::Settled, mid_march());
    settled.income_kind = Some(IncomeKind::New);
    let mut pending = row(12_000, TransactionStatus::Pending, mid_march());
    pending.income_kind = Some(IncomeKind::New);

    assert_eq!(
        row_net_contribution(&settled, 2026, 3, false),
        Money::from_minor(12_000)
    );
    assert_eq!(row_net_contribution(&pending, 2026, 3, false), Money::ZERO);
}

#[test]
fn pending_from_the_last_business_day_belongs_to_the_next_month() {
    // Tue 2026-03-31 is March's last business day: deferred out of March's net.
    let last_bday = NaiveDate::from_ymd_opt(2026, 3, 31).unwrap();
    let pending = row(-4_000, TransactionStatus::Pending, last_bday);
    assert_eq!(row_net_contribution(&pending, 2026, 3, false), Money::ZERO);
    // The same row settled is not deferred.
    let settled = row(-4_000, TransactionStatus::Settled, last_bday);
    assert_eq!(
        row_net_contribution(&settled, 2026, 3, false),
        Money::from_minor(-4_000)
    );
}

#[test]
fn rollover_and_correction_rows_count_like_carryover() {
    let mut rollover = row(-12_345, TransactionStatus::Settled, mid_march());
    rollover.is_rollover = true;
    let mut correction = row(2_930, TransactionStatus::Settled, mid_march());
    correction.is_carryover_correction = true;
    assert_eq!(
        row_net_contribution(&rollover, 2026, 3, false),
        Money::from_minor(-12_345)
    );
    assert_eq!(
        row_net_contribution(&correction, 2026, 3, false),
        Money::from_minor(2_930)
    );
}
