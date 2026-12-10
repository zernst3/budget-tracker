//! Unit tests for [`super::build_cash_flow`] and [`super::classify_posted`]
//! (`ORCH-NEW-PATH-TESTS-1`). Every fixture is made up (public repo).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashSet;

use chrono::{NaiveDate, TimeZone, Utc};

use super::*;
use crate::enums::{IncomeKind, TransactionSource};
use crate::ids::{CategoryId, MonthId, UserId};

fn day(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
}

/// A posted, untriaged row on `account` for `cents` (signed).
fn txn(account: Option<AccountId>, cents: i64) -> Transaction {
    let now = Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap();
    Transaction {
        id: TransactionId::generate(),
        user_id: UserId::generate(),
        month_id: MonthId::generate(),
        category_id: None,
        account_id: account,
        date: day(5),
        amount: Money::from_minor(cents),
        description: "TEST ROW".to_owned(),
        source: TransactionSource::Plaid,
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

fn spending(account: AccountId, cents: i64) -> Transaction {
    let mut t = txn(Some(account), cents);
    t.category_id = Some(CategoryId::generate());
    t
}

fn card_payment(account: AccountId, cents: i64) -> Transaction {
    let mut t = txn(Some(account), cents);
    t.is_transfer = true;
    t.plaid_category = Some("LOAN_PAYMENTS_CREDIT_CARD_PAYMENT".to_owned());
    t
}

fn pending(account: Option<AccountId>, cents: i64) -> Transaction {
    let mut t = txn(account, cents);
    t.status = TransactionStatus::Pending;
    t
}

fn balance(label: &str, posted: i64, available: Option<i64>, reserved: bool) -> CashAccountBalance {
    CashAccountBalance {
        account_label: label.to_owned(),
        posted: Money::from_minor(posted),
        bank_available: available.map(Money::from_minor),
        reserved,
        updated_at: Utc.with_ymd_and_hms(2026, 12, 10, 9, 0, 0).unwrap(),
    }
}

fn checking(id: AccountId, posted: i64, available: Option<i64>) -> CashAccount {
    CashAccount {
        label: "Demo Bank ••••0001".to_owned(),
        account_id: Some(id),
        balance: Some(balance("Demo Bank ••••0001", posted, available, false)),
    }
}

fn no_splits() -> HashSet<TransactionId> {
    HashSet::new()
}

// --- the four required cases -------------------------------------------------

#[test]
fn card_payment_is_money_out_but_not_spending() {
    let chk = AccountId::generate();
    let rows = vec![spending(chk, -4_000), card_payment(chk, -50_000)];
    let report = build_cash_flow(&[checking(chk, 100_000, None)], &rows, &[]);

    assert_eq!(
        report.month.total(FlowLine::Spending),
        Money::from_minor(4_000)
    );
    assert_eq!(
        report.month.total(FlowLine::CardPayments),
        Money::from_minor(50_000)
    );
    assert_eq!(report.month.money_out, Money::from_minor(54_000));
    assert_eq!(report.month.net_change, Money::from_minor(-54_000));
}

#[test]
fn card_payment_without_a_bank_category_is_a_transfer_not_spending() {
    let chk = AccountId::generate();
    let mut csv_payment = card_payment(chk, -20_000);
    csv_payment.plaid_category = None;
    assert_eq!(
        classify_posted(&csv_payment, &no_splits()),
        Some(FlowLine::TransfersOut)
    );
    let report = build_cash_flow(&[checking(chk, 0, None)], &[csv_payment], &[]);
    assert_eq!(report.month.total(FlowLine::Spending), Money::ZERO);
}

#[test]
fn pending_inflow_is_listed_but_never_added_to_the_projection() {
    let chk = AccountId::generate();
    let open = vec![pending(Some(chk), -2_500), pending(Some(chk), 300_000)];
    let report = build_cash_flow(&[checking(chk, 100_000, None)], &[], &open);

    let ap = &report.after_pending;
    assert_eq!(ap.posted, Money::from_minor(100_000));
    assert_eq!(ap.pending_out, Money::from_minor(2_500));
    assert_eq!(
        ap.expected_cash,
        Money::from_minor(97_500),
        "posted - pending out; the $3,000 pending deposit is not added"
    );
    assert_eq!(ap.pending_inflows.len(), 1);
    assert_eq!(ap.pending_inflows_total, Money::from_minor(300_000));

    let row = &report.accounts[0];
    assert_eq!(row.pending_in, Money::from_minor(300_000));
    assert_eq!(
        row.available,
        Some(Money::from_minor(97_500)),
        "the computed available does not add pending money in either"
    );
    // A pending deposit is never money in for the month.
    assert_eq!(report.month.money_in, Money::ZERO);
}

#[test]
fn available_uses_the_bank_figure_else_posted_minus_pending_out() {
    let (a, b, c) = (
        AccountId::generate(),
        AccountId::generate(),
        AccountId::generate(),
    );
    let accounts = vec![
        checking(a, 100_000, Some(90_000)),
        checking(b, 50_000, None),
        CashAccount {
            label: "No balance yet".to_owned(),
            account_id: Some(c),
            balance: None,
        },
    ];
    let open = vec![pending(Some(a), -1_000), pending(Some(b), -7_000)];
    let report = build_cash_flow(&accounts, &[], &open);

    let bank = &report.accounts[0];
    assert_eq!(bank.available, Some(Money::from_minor(90_000)));
    assert_eq!(bank.available_source, Some(AvailableSource::Bank));
    assert_eq!(
        bank.pending_out,
        Money::from_minor(10_000),
        "the bank's own holds"
    );
    assert_eq!(bank.pending_out_listed, Money::from_minor(1_000));

    let computed = &report.accounts[1];
    assert_eq!(computed.available, Some(Money::from_minor(43_000)));
    assert_eq!(computed.available_source, Some(AvailableSource::Computed));

    let missing = &report.accounts[2];
    assert_eq!(missing.posted, None);
    assert_eq!(missing.available, None);
    assert_eq!(missing.available_source, None);

    assert_eq!(report.totals.posted, Money::from_minor(150_000));
    assert_eq!(report.totals.available, Money::from_minor(133_000));
    assert_eq!(report.totals.accounts_without_balance, 1);
}

#[test]
fn refund_is_money_in() {
    let chk = AccountId::generate();
    let refund = spending(chk, 1_999);
    assert_eq!(
        classify_posted(&refund, &no_splits()),
        Some(FlowLine::Refunds)
    );
    assert_eq!(FlowLine::Refunds.direction(), FlowDirection::In);

    let report = build_cash_flow(&[checking(chk, 0, None)], &[refund], &[]);
    assert_eq!(
        report.month.total(FlowLine::Refunds),
        Money::from_minor(1_999)
    );
    assert_eq!(report.month.money_in, Money::from_minor(1_999));
    assert_eq!(report.month.total(FlowLine::Spending), Money::ZERO);
}

// --- the rest of the classification table -------------------------------------

#[test]
fn only_posted_income_counts_as_income() {
    let chk = AccountId::generate();
    let mut pay = txn(Some(chk), 250_000);
    pay.income_kind = Some(IncomeKind::Budgeted);
    let mut pending_pay = pay.clone();
    pending_pay.id = TransactionId::generate();
    pending_pay.status = TransactionStatus::Pending;

    let report = build_cash_flow(&[checking(chk, 0, None)], &[pay, pending_pay], &[]);
    assert_eq!(
        report.month.total(FlowLine::Income),
        Money::from_minor(250_000)
    );
    assert_eq!(report.month.lines[0].transactions.len(), 1);
}

#[test]
fn untriaged_rows_are_unclassified_not_guessed() {
    let chk = AccountId::generate();
    let rows = vec![txn(Some(chk), -1_234), txn(Some(chk), 4_321)];
    let report = build_cash_flow(&[checking(chk, 0, None)], &rows, &[]);
    assert_eq!(
        report.month.total(FlowLine::UnclassifiedOut),
        Money::from_minor(1_234)
    );
    assert_eq!(
        report.month.total(FlowLine::UnclassifiedIn),
        Money::from_minor(4_321)
    );

    let mut odd = txn(Some(chk), -500);
    odd.income_kind = Some(IncomeKind::New);
    assert_eq!(
        classify_posted(&odd, &no_splits()),
        Some(FlowLine::UnclassifiedOut),
        "an outflow marked income is shown, not guessed at"
    );
}

#[test]
fn transfers_and_held_money_have_their_own_lines() {
    let chk = AccountId::generate();
    let mut to_savings = txn(Some(chk), -30_000);
    to_savings.is_transfer = true;
    to_savings.plaid_category = Some("TRANSFER_OUT_SAVINGS".to_owned());
    let mut from_savings = txn(Some(chk), 10_000);
    from_savings.is_transfer = true;
    let mut held = txn(Some(chk), 80_000);
    held.is_transfer = true;
    held.held_label = Some("Deposit held for a friend".to_owned());

    let s = no_splits();
    assert_eq!(
        classify_posted(&to_savings, &s),
        Some(FlowLine::TransfersOut)
    );
    assert_eq!(
        classify_posted(&from_savings, &s),
        Some(FlowLine::TransfersIn)
    );
    assert_eq!(classify_posted(&held, &s), Some(FlowLine::HeldIn));
    let mut paid_back = held.clone();
    paid_back.amount = Money::from_minor(-80_000);
    assert_eq!(classify_posted(&paid_back, &s), Some(FlowLine::HeldOut));
}

#[test]
fn a_split_bank_row_counts_once_through_its_parts() {
    let chk = AccountId::generate();
    let mut parent = txn(Some(chk), -10_000);
    parent.is_transfer = true;
    let mut part_a = spending(chk, -6_000);
    part_a.split_parent_id = Some(parent.id);
    let mut part_b = spending(chk, -4_000);
    part_b.split_parent_id = Some(parent.id);

    let report = build_cash_flow(&[checking(chk, 0, None)], &[parent, part_a, part_b], &[]);
    assert_eq!(
        report.month.total(FlowLine::Spending),
        Money::from_minor(10_000)
    );
    assert_eq!(report.month.total(FlowLine::TransfersOut), Money::ZERO);
    assert_eq!(report.month.money_out, Money::from_minor(10_000));
}

#[test]
fn system_rows_placeholders_and_card_purchases_are_not_bank_cash() {
    let chk = AccountId::generate();
    let card = AccountId::generate();
    let mut rollover = txn(None, 50_000);
    rollover.is_rollover = true;
    let mut correction = spending(chk, -1_000);
    correction.is_carryover_correction = true;
    let mut placeholder = spending(chk, -9_000);
    placeholder.status = TransactionStatus::Expected;
    let card_purchase = spending(card, -7_500);
    let manual_no_account = {
        let mut t = txn(None, -2_000);
        t.category_id = Some(CategoryId::generate());
        t
    };

    let rows = vec![
        rollover,
        correction,
        placeholder.clone(),
        card_purchase,
        manual_no_account,
    ];
    let open = vec![placeholder, pending(Some(card), -3_000)];
    let report = build_cash_flow(&[checking(chk, 100_000, None)], &rows, &open);

    assert_eq!(report.month.money_in, Money::ZERO);
    assert_eq!(report.month.money_out, Money::ZERO);
    assert_eq!(report.month.rows_without_account, 1);
    assert_eq!(
        report.after_pending.expected_cash,
        Money::from_minor(100_000),
        "an expected placeholder and a pending card charge do not touch bank cash"
    );
}

#[test]
fn a_charge_the_bank_already_took_out_is_not_subtracted_twice() {
    // The bank posted the charges (available == posted) but Plaid's list still
    // says pending: expected cash is the bank's figure, not posted minus them.
    let chk = AccountId::generate();
    let open = vec![pending(Some(chk), -40_000), pending(Some(chk), -20_000)];
    let report = build_cash_flow(&[checking(chk, 300_000, Some(300_000))], &[], &open);
    let row = &report.accounts[0];
    assert_eq!(row.pending_out, Money::ZERO);
    assert_eq!(row.pending_out_listed, Money::from_minor(60_000));
    assert_eq!(report.totals.pending_out, Money::ZERO);
    let ap = &report.after_pending;
    assert_eq!(ap.pending_out, Money::ZERO);
    assert_eq!(ap.expected_cash, Money::from_minor(300_000));
}

#[test]
fn a_bank_figure_above_posted_falls_back_to_the_listed_pending() {
    // An overdraft line can lift "available" above posted; it says nothing
    // about holds, so the listed pending money out is still subtracted.
    let chk = AccountId::generate();
    let report = build_cash_flow(
        &[checking(chk, 100_000, Some(150_000))],
        &[],
        &[pending(Some(chk), -2_500)],
    );
    assert_eq!(report.accounts[0].pending_out, Money::from_minor(2_500));
    assert_eq!(
        report.after_pending.expected_cash,
        Money::from_minor(97_500)
    );
}

#[test]
fn unassigned_pending_out_is_listed_apart_with_its_own_figure() {
    let chk = AccountId::generate();
    let open = vec![pending(None, -4_200), pending(None, 1_000)];
    let report = build_cash_flow(&[checking(chk, 100_000, None)], &[], &open);
    let ap = &report.after_pending;
    assert_eq!(ap.expected_cash, Money::from_minor(100_000));
    assert_eq!(ap.unassigned_pending_out.len(), 1);
    assert_eq!(
        ap.expected_cash_if_unassigned_from_bank,
        Money::from_minor(95_800)
    );
    assert_eq!(ap.pending_inflows_total, Money::from_minor(1_000));
}

#[test]
fn reserved_accounts_are_marked_and_can_be_left_out() {
    let (chk, sav) = (AccountId::generate(), AccountId::generate());
    let accounts = vec![
        checking(chk, 100_000, None),
        CashAccount {
            label: "Demo Bank ••••0002".to_owned(),
            account_id: Some(sav),
            balance: Some(balance("Demo Bank ••••0002", 500_000, None, true)),
        },
    ];
    let report = build_cash_flow(&accounts, &[], &[pending(Some(chk), -1_000)]);
    assert!(report.accounts[1].reserved);
    assert_eq!(report.totals.reserved_posted, Money::from_minor(500_000));
    assert_eq!(
        report.after_pending.expected_cash,
        Money::from_minor(599_000)
    );
    assert_eq!(
        report.after_pending.expected_cash_excluding_reserved,
        Money::from_minor(99_000)
    );
}
