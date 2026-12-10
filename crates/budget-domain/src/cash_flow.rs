//! Cash flow (`/cash-flow`): what is in the bank accounts, how cash moved this
//! month, and what is left once pending charges clear.
//!
//! This is a BALANCE view (`BUDGET-CASH-1`). It reads balances and posted
//! transactions; it never feeds a balance into budget-category math, and
//! nothing in the budget reads it back.
//!
//! [`build_cash_flow`] is the single, pure calculation (no I/O). The server
//! loads its inputs in parallel and maps the [`CashFlowReport`] to DTOs.
//!
//! ## The owner's two hard rules
//!
//! 1. **Income is never counted ahead of cash.** Only POSTED (`Settled`) rows
//!    are money in. A pending inflow (a deposit that has not posted, held
//!    money that has not arrived) is listed in
//!    [`AfterPending::pending_inflows`] and is NEVER added to any projection.
//! 2. **Card payments are transfers, not expenses.** A card payment is cash
//!    leaving the bank account, so it is money out, on its own
//!    [`FlowLine::CardPayments`] line. It is never part of
//!    [`FlowLine::Spending`]: the purchases were already counted when they
//!    were made on the card.
//!
//! ## Classification (reuses the triage decisions, adds no new rule)
//!
//! A posted row on a bank account goes to exactly one line, in this order:
//!
//! | Row                                         | Line                       |
//! |---------------------------------------------|----------------------------|
//! | not `Settled`, a carryover row, zero amount | none (not a cash movement) |
//! | the bank row of a split (`split_parent_id` of another row) | none: its parts are classified instead |
//! | held money (`held_label`)                   | `HeldIn` / `HeldOut`       |
//! | transfer, outflow, card-payment category    | `CardPayments`             |
//! | transfer, other outflow                     | `TransfersOut`             |
//! | transfer, inflow                            | `TransfersIn`              |
//! | income (`income_kind`), inflow              | `Income`                   |
//! | category set, outflow                       | `Spending`                 |
//! | category set, inflow                        | `Refunds`                  |
//! | anything else (not triaged yet, or an outflow marked income) | `UnclassifiedIn` / `UnclassifiedOut` |
//!
//! `is_transfer`, `income_kind`, `category_id` and `held_label` are the
//! triage decisions the rest of the app already uses (`BUDGET-TRANSFER-EXCLUDE-1`,
//! `BUDGET-POINTS-INCOME-1`, `docs/PLAID_SYNC_DESIGN.md` §2.11). The only use
//! of Plaid's category is to name a transfer outflow a card payment, through
//! the same test the triage transfer suggestion uses
//! ([`plaid_category_is_card_payment`]). A transfer with no such category (CSV
//! mode) stays in `TransfersOut`: it is still not spending, and the page does
//! not guess which kind it was.
//!
//! Rows on non-bank accounts (credit cards, brokerages) are not cash in the
//! bank and are left out. Posted rows with no account at all are counted in
//! [`MonthFlows::rows_without_account`] and left out, so the page can say so.

use std::collections::HashSet;
use std::hash::BuildHasher;

use chrono::{DateTime, NaiveDate, Utc};

use crate::enums::TransactionStatus;
use crate::ids::{AccountId, TransactionId};
use crate::money::Money;
use crate::predicates::plaid_category_is_card_payment;
use crate::transaction::Transaction;

#[cfg(test)]
mod tests;

// ===========================================================================
// Inputs
// ===========================================================================

/// One stored cash balance as the Cash flow page reads it: the
/// `cash_balances` row plus the bank's own "available" figure (m0025) and the
/// time it was last written (`RUST-SEAORM-PROJECTION-TYPES-1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashAccountBalance {
    /// The balance's account label (`"Bank of America ••••1234"`).
    pub account_label: String,
    /// The posted balance (Plaid `balances.current`, or a CSV ending balance).
    pub posted: Money,
    /// Plaid `balances.available`, when the bank reported one. `None` for CSV
    /// and hand-entered balances.
    pub bank_available: Option<Money>,
    /// `true` for an emergency-fund (reserved) account (`BUDGET-CASH-1`).
    pub reserved: bool,
    /// When the balance was last written: the last sync or import (UTC).
    pub updated_at: DateTime<Utc>,
}

/// One bank account on the page: a checking or savings account, the stored
/// balance that belongs to it (if any), or both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashAccount {
    /// What the page calls the account.
    pub label: String,
    /// The account row its transactions carry. `None` for a balance with no
    /// matching account row (its pending money cannot be attributed).
    pub account_id: Option<AccountId>,
    /// The stored balance. `None` when the account has no balance on file.
    pub balance: Option<CashAccountBalance>,
}

// ===========================================================================
// Output
// ===========================================================================

/// Where a row's "available" figure came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvailableSource {
    /// The bank's own figure (Plaid `balances.available`).
    Bank,
    /// Computed here: posted minus pending money out.
    Computed,
}

/// Section 1: one bank account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashAccountRow {
    /// What the page calls the account.
    pub label: String,
    /// The account row, when known.
    pub account_id: Option<AccountId>,
    /// The posted balance; `None` when no balance is on file.
    pub posted: Option<Money>,
    /// Pending money out that is not yet in the bank's balance, as a positive
    /// amount: what "after pending clears" subtracts. With a bank "available"
    /// figure at or below posted it is `posted - available` (the bank's own
    /// holds), so a charge the bank has already taken out is not subtracted a
    /// second time while Plaid still lists it as pending. Otherwise it is
    /// [`Self::pending_out_listed`].
    pub pending_out: Money,
    /// The open pending rows' money out on this account, as a positive amount,
    /// whether or not the bank's balance already includes them.
    pub pending_out_listed: Money,
    /// Pending money in, as a positive amount. Shown, never counted.
    pub pending_in: Money,
    /// The available figure; `None` when no balance is on file.
    pub available: Option<Money>,
    /// Where [`Self::available`] came from; `None` exactly when it is `None`.
    pub available_source: Option<AvailableSource>,
    /// `true` for an emergency-fund (reserved) account.
    pub reserved: bool,
    /// When the balance was last synced or imported.
    pub last_synced: Option<DateTime<Utc>>,
}

/// Section 1: the total row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashAccountTotals {
    /// Sum of the posted balances on file.
    pub posted: Money,
    /// Sum of pending money out, all bank accounts (positive).
    pub pending_out: Money,
    /// Sum of pending money in, all bank accounts (positive).
    pub pending_in: Money,
    /// Sum of the available figures on file (bank and computed alike).
    pub available: Money,
    /// The part of [`Self::posted`] held in reserved accounts.
    pub reserved_posted: Money,
    /// How many accounts have no balance on file (left out of the sums above,
    /// except their pending money).
    pub accounts_without_balance: usize,
}

/// Which way a [`FlowLine`] moves cash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowDirection {
    /// Money into the bank accounts.
    In,
    /// Money out of the bank accounts.
    Out,
}

/// Section 2: one line of this month's cash movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlowLine {
    /// Posted income deposits (`income_kind` set).
    Income,
    /// Posted inflows in an expense category: refunds and credits.
    Refunds,
    /// Posted transfers in from another account.
    TransfersIn,
    /// Posted money held for someone else, received.
    HeldIn,
    /// Posted inflows nobody has classified yet.
    UnclassifiedIn,
    /// Posted outflows in an expense category. Never includes card payments.
    Spending,
    /// Posted card payments: cash leaving, not spending.
    CardPayments,
    /// Posted transfers out to savings, investments or another account (and
    /// card payments the bank gave no category for).
    TransfersOut,
    /// Posted held money paid back or passed on.
    HeldOut,
    /// Posted outflows nobody has classified yet.
    UnclassifiedOut,
}

impl FlowLine {
    /// Every line, in display order: money in, then money out.
    pub const ALL: [Self; 10] = [
        Self::Income,
        Self::Refunds,
        Self::TransfersIn,
        Self::HeldIn,
        Self::UnclassifiedIn,
        Self::Spending,
        Self::CardPayments,
        Self::TransfersOut,
        Self::HeldOut,
        Self::UnclassifiedOut,
    ];

    /// Which way this line moves cash.
    #[must_use]
    pub const fn direction(self) -> FlowDirection {
        match self {
            Self::Income
            | Self::Refunds
            | Self::TransfersIn
            | Self::HeldIn
            | Self::UnclassifiedIn => FlowDirection::In,
            Self::Spending
            | Self::CardPayments
            | Self::TransfersOut
            | Self::HeldOut
            | Self::UnclassifiedOut => FlowDirection::Out,
        }
    }
}

/// One transaction listed under a line or a pending list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowTxn {
    /// The transaction.
    pub id: TransactionId,
    /// Its date.
    pub date: NaiveDate,
    /// What the ledger shows for it (the owner's name, else the bank's).
    pub name: String,
    /// Signed amount: negative = out, positive = in.
    pub amount: Money,
    /// The account it is on, when known.
    pub account_id: Option<AccountId>,
}

impl FlowTxn {
    fn of(txn: &Transaction) -> Self {
        Self {
            id: txn.id,
            date: txn.date,
            name: txn.display_name().to_owned(),
            amount: txn.amount,
            account_id: txn.account_id,
        }
    }
}

/// Section 2: one line's total and its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowLineTotal {
    /// The line.
    pub line: FlowLine,
    /// The line's total as a positive amount.
    pub total: Money,
    /// The rows behind it, oldest first.
    pub transactions: Vec<FlowTxn>,
}

/// Section 2: this month's cash movement on the bank accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthFlows {
    /// Every [`FlowLine`], in [`FlowLine::ALL`] order (empty lines included).
    pub lines: Vec<FlowLineTotal>,
    /// Sum of the money-in lines (positive).
    pub money_in: Money,
    /// Sum of the money-out lines (positive).
    pub money_out: Money,
    /// `money_in - money_out`.
    pub net_change: Money,
    /// Posted rows this month with no account, left out of every line.
    pub rows_without_account: usize,
}

impl MonthFlows {
    /// The total of one line.
    #[must_use]
    pub fn total(&self, line: FlowLine) -> Money {
        self.lines
            .iter()
            .find(|l| l.line == line)
            .map_or(Money::ZERO, |l| l.total)
    }
}

/// Section 3: what is left once pending charges clear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterPending {
    /// Posted balances of the accounts that have one.
    pub posted: Money,
    /// Pending money out on those same accounts (positive).
    pub pending_out: Money,
    /// `posted - pending_out`. Pending inflows are NEVER added.
    pub expected_cash: Money,
    /// [`Self::expected_cash`] for the accounts that are not reserved.
    pub expected_cash_excluding_reserved: Money,
    /// Pending inflows on bank accounts or with no account: listed, marked
    /// "not counted until it posts", and never added to anything.
    pub pending_inflows: Vec<FlowTxn>,
    /// Their sum (positive), for display only.
    pub pending_inflows_total: Money,
    /// Pending outflows with no account: the page cannot tell whether they
    /// will come out of a bank account or a card, so they are listed apart.
    pub unassigned_pending_out: Vec<FlowTxn>,
    /// [`Self::expected_cash`] minus the unassigned pending outflows: the
    /// figure if all of them come out of the bank accounts.
    pub expected_cash_if_unassigned_from_bank: Money,
}

/// The whole page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashFlowReport {
    /// Section 1 rows.
    pub accounts: Vec<CashAccountRow>,
    /// Section 1 total row.
    pub totals: CashAccountTotals,
    /// Section 2.
    pub month: MonthFlows,
    /// Section 3.
    pub after_pending: AfterPending,
}

// ===========================================================================
// The calculation
// ===========================================================================

/// The posted line a row belongs to, or `None` when it is not a posted cash
/// movement (see the module table). `split_parents` holds the ids of bank rows
/// that were split into parts; those are skipped because their parts are
/// classified instead, so the money counts once.
#[must_use]
pub fn classify_posted<S: BuildHasher>(
    txn: &Transaction,
    split_parents: &HashSet<TransactionId, S>,
) -> Option<FlowLine> {
    if txn.status != TransactionStatus::Settled
        || txn.is_carryover()
        || txn.amount.is_zero()
        || split_parents.contains(&txn.id)
    {
        return None;
    }
    let inflow = txn.amount.is_positive();
    let line = if txn.is_held() {
        if inflow {
            FlowLine::HeldIn
        } else {
            FlowLine::HeldOut
        }
    } else if txn.is_transfer {
        if inflow {
            FlowLine::TransfersIn
        } else if txn
            .plaid_category
            .as_deref()
            .is_some_and(plaid_category_is_card_payment)
        {
            FlowLine::CardPayments
        } else {
            FlowLine::TransfersOut
        }
    } else if txn.is_income() {
        // Triage refuses an outflow marked income; if one exists anyway it is
        // shown as unclassified rather than guessed at.
        if inflow {
            FlowLine::Income
        } else {
            FlowLine::UnclassifiedOut
        }
    } else if txn.category_id.is_some() {
        if inflow {
            FlowLine::Refunds
        } else {
            FlowLine::Spending
        }
    } else if inflow {
        FlowLine::UnclassifiedIn
    } else {
        FlowLine::UnclassifiedOut
    };
    Some(line)
}

/// Whether a row is an open bank-side pending charge or deposit. Manual
/// `expected` placeholders are budget reminders, not money at the bank, so
/// they are not pending here.
fn is_bank_pending(txn: &Transaction) -> bool {
    txn.status == TransactionStatus::Pending && !txn.is_carryover() && !txn.amount.is_zero()
}

/// Build the Cash flow page from its inputs.
///
/// - `accounts`: the bank accounts (checking and savings) with their stored
///   balances, in display order.
/// - `month_rows`: every transaction of the current month.
/// - `open_pending`: the user's open pending rows (may include `expected`
///   placeholders and rows on other accounts; both are filtered here).
///
/// Pure and total: the same inputs always give the same report.
#[must_use]
pub fn build_cash_flow(
    accounts: &[CashAccount],
    month_rows: &[Transaction],
    open_pending: &[Transaction],
) -> CashFlowReport {
    let bank_ids: HashSet<AccountId> = accounts.iter().filter_map(|a| a.account_id).collect();

    let rows: Vec<CashAccountRow> = accounts
        .iter()
        .map(|a| account_row(a, open_pending))
        .collect();
    let totals = account_totals(&rows);
    let month = month_flows(month_rows, &bank_ids);
    let after_pending = after_pending(&rows, open_pending, &bank_ids);

    CashFlowReport {
        accounts: rows,
        totals,
        month,
        after_pending,
    }
}

fn account_row(account: &CashAccount, open_pending: &[Transaction]) -> CashAccountRow {
    let (mut pending_out, mut pending_in) = (Money::ZERO, Money::ZERO);
    if let Some(id) = account.account_id {
        for txn in open_pending
            .iter()
            .filter(|t| is_bank_pending(t) && t.account_id == Some(id))
        {
            if txn.amount.is_negative() {
                pending_out += txn.amount.abs();
            } else {
                pending_in += txn.amount;
            }
        }
    }
    let balance = account.balance.as_ref();
    let posted = balance.map(|b| b.posted);
    let pending_out_listed = pending_out;
    let (available, available_source, pending_out) = match balance {
        Some(b) => match b.bank_available {
            // The bank's figure already nets the charges it has taken out or
            // is holding. Plaid's pending list can lag the balance by hours
            // (a charge posts at the bank, the balance drops, the row still
            // says pending), so trust the bank's holds rather than the list.
            // Above posted (an overdraft line) it says nothing about holds.
            Some(bank) if bank <= b.posted => {
                (Some(bank), Some(AvailableSource::Bank), b.posted - bank)
            }
            Some(bank) => (Some(bank), Some(AvailableSource::Bank), pending_out),
            // Pending inflows are never added (income is not counted ahead
            // of cash), so the computed figure only subtracts.
            None => (
                Some(b.posted - pending_out),
                Some(AvailableSource::Computed),
                pending_out,
            ),
        },
        None => (None, None, pending_out),
    };
    CashAccountRow {
        label: account.label.clone(),
        account_id: account.account_id,
        posted,
        pending_out,
        pending_out_listed,
        pending_in,
        available,
        available_source,
        reserved: balance.is_some_and(|b| b.reserved),
        last_synced: balance.map(|b| b.updated_at),
    }
}

fn account_totals(rows: &[CashAccountRow]) -> CashAccountTotals {
    CashAccountTotals {
        posted: rows.iter().filter_map(|r| r.posted).sum(),
        pending_out: rows.iter().map(|r| r.pending_out).sum(),
        pending_in: rows.iter().map(|r| r.pending_in).sum(),
        available: rows.iter().filter_map(|r| r.available).sum(),
        reserved_posted: rows
            .iter()
            .filter(|r| r.reserved)
            .filter_map(|r| r.posted)
            .sum(),
        accounts_without_balance: rows.iter().filter(|r| r.posted.is_none()).count(),
    }
}

fn month_flows(month_rows: &[Transaction], bank_ids: &HashSet<AccountId>) -> MonthFlows {
    let split_parents: HashSet<TransactionId> = month_rows
        .iter()
        .filter_map(|t| t.split_parent_id)
        .collect();

    let mut by_line: Vec<FlowLineTotal> = FlowLine::ALL
        .iter()
        .map(|&line| FlowLineTotal {
            line,
            total: Money::ZERO,
            transactions: Vec::new(),
        })
        .collect();
    let mut rows_without_account = 0;

    let mut sorted: Vec<&Transaction> = month_rows.iter().collect();
    sorted.sort_by_key(|t| (t.date, t.created_at));
    for txn in sorted {
        let Some(line) = classify_posted(txn, &split_parents) else {
            continue;
        };
        match txn.account_id {
            None => {
                rows_without_account += 1;
                continue;
            }
            Some(id) if !bank_ids.contains(&id) => continue,
            Some(_) => {}
        }
        if let Some(slot) = by_line.iter_mut().find(|l| l.line == line) {
            slot.total += txn.amount.abs();
            slot.transactions.push(FlowTxn::of(txn));
        }
    }

    let sum_dir = |dir: FlowDirection| -> Money {
        by_line
            .iter()
            .filter(|l| l.line.direction() == dir)
            .map(|l| l.total)
            .sum()
    };
    let money_in = sum_dir(FlowDirection::In);
    let money_out = sum_dir(FlowDirection::Out);
    MonthFlows {
        lines: by_line,
        money_in,
        money_out,
        net_change: money_in - money_out,
        rows_without_account,
    }
}

fn after_pending(
    rows: &[CashAccountRow],
    open_pending: &[Transaction],
    bank_ids: &HashSet<AccountId>,
) -> AfterPending {
    let with_balance = || rows.iter().filter_map(|r| r.posted.map(|p| (r, p)));
    let posted: Money = with_balance().map(|(_, p)| p).sum();
    let pending_out: Money = with_balance().map(|(r, _)| r.pending_out).sum();
    let expected_cash = posted - pending_out;
    let expected_cash_excluding_reserved: Money = with_balance()
        .filter(|(r, _)| !r.reserved)
        .map(|(r, p)| p - r.pending_out)
        .sum();

    let mut pending: Vec<&Transaction> =
        open_pending.iter().filter(|t| is_bank_pending(t)).collect();
    pending.sort_by_key(|t| (t.date, t.created_at));
    let on_bank_or_unknown =
        |t: &&Transaction| t.account_id.is_none_or(|id| bank_ids.contains(&id));

    let pending_inflows: Vec<FlowTxn> = pending
        .iter()
        .copied()
        .filter(|t| on_bank_or_unknown(t) && t.amount.is_positive())
        .map(FlowTxn::of)
        .collect();
    let pending_inflows_total = pending_inflows.iter().map(|t| t.amount).sum();
    let unassigned_pending_out: Vec<FlowTxn> = pending
        .iter()
        .copied()
        .filter(|t| t.account_id.is_none() && t.amount.is_negative())
        .map(FlowTxn::of)
        .collect();
    let unassigned_out_total: Money = unassigned_pending_out.iter().map(|t| t.amount.abs()).sum();

    AfterPending {
        posted,
        pending_out,
        expected_cash,
        expected_cash_excluding_reserved,
        pending_inflows,
        pending_inflows_total,
        unassigned_pending_out,
        expected_cash_if_unassigned_from_bank: expected_cash - unassigned_out_total,
    }
}
