//! Ledger cash flow for the goals-based review (`docs/PORTFOLIO_REVIEW_REDESIGN.md`
//! §4, stage 2): trailing 12-month average monthly spending and income, and
//! the savings rate, computed in code from the ledger.
//!
//! ## Not the Cash flow page's figures
//!
//! [`crate::cash_flow`] (the `/cash-flow` page) answers a different question:
//! how much cash left or reached the bank this month, so a purchase paid from
//! a fund or the buffer still counts there as money out. This module answers
//! what the budget spent, for a savings rate, so it leaves out fund draws and
//! buffer-financed rows and nets refunds into spending. Both treat transfers
//! (card payments included) as not spending, and both count income only once
//! it has posted. The two names were split when both features landed in one
//! release (2026-12-11); keep each definition next to its own question.
//!
//! ## The window
//!
//! The 12 calendar months BEFORE the current one ([`trailing_window`]). The
//! current month is left out because it is unfinished. Averages divide by the
//! number of those months the ledger actually has (`months_observed`), never
//! by 12 when fewer exist, so a short history is reported as short.
//!
//! ## Income is never counted ahead of cash
//!
//! A row is income only when it has POSTED and the owner has classified it:
//! settled ([`counts_in_actual`]), carrying an income kind, and not a transfer,
//! held money, a carryover row or a matched placeholder
//! ([`counts_as_posted_income`]). A pending deposit, an expected paycheck and
//! held money (a security deposit kept for someone else) are not income.
//!
//! ## Spending
//!
//! Settled outflows net of refunds, with the same exclusions as the annual
//! actuals table: no transfers, carryover rows, income, fund draws, matched
//! placeholders, held money, or buffer-financed full-price rows (their
//! installments count instead). A settled INFLOW nobody has classified is
//! neither income nor a refund yet, so it is left out
//! ([`counts_as_actual_spending`]).

use std::collections::{BTreeSet, HashSet};

use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::ids::TransactionId;
use crate::money::Money;
use crate::predicates::counts_in_actual;
use crate::transaction::Transaction;

/// How many complete months the trailing window spans.
pub const TRAILING_MONTHS: u32 = 12;

/// A calendar month, `(year, month 1..=12)`, ordered chronologically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct YearMonth {
    /// Calendar year.
    pub year: i32,
    /// Month, 1..=12.
    pub month: u32,
}

impl YearMonth {
    /// The month containing `date`.
    #[must_use]
    pub fn of(date: NaiveDate) -> Self {
        Self {
            year: date.year(),
            month: date.month(),
        }
    }

    /// The month `n` months before this one.
    #[must_use]
    pub const fn minus_months(self, n: u32) -> Self {
        // Months since year 0, as i64 so no step can overflow.
        let index = self.year as i64 * 12 + (self.month as i64 - 1) - n as i64;
        let year = index.div_euclid(12);
        let month = index.rem_euclid(12) + 1;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Self {
            year: year as i32,
            month: month as u32,
        }
    }
}

/// The trailing window: `first..=last`, both inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailingWindow {
    /// Oldest month in the window.
    pub first: YearMonth,
    /// Newest month in the window (the month before `today`'s).
    pub last: YearMonth,
}

impl TrailingWindow {
    /// Whether `ym` falls inside the window.
    #[must_use]
    pub fn contains(&self, ym: YearMonth) -> bool {
        self.first <= ym && ym <= self.last
    }
}

/// The [`TRAILING_MONTHS`] complete months before the month of `today` (a
/// home-timezone date).
#[must_use]
pub const fn trailing_window(today: YearMonth) -> TrailingWindow {
    TrailingWindow {
        first: today.minus_months(TRAILING_MONTHS),
        last: today.minus_months(1),
    }
}

/// One ledger month's rows.
#[derive(Debug, Clone)]
pub struct LedgerMonth {
    /// Which month.
    pub month: YearMonth,
    /// Every transaction in it.
    pub transactions: Vec<Transaction>,
}

/// Trailing cash flow, computed from the ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerCashFlow {
    /// The window considered.
    pub window: TrailingWindow,
    /// How many months in the window the ledger has (0..=12).
    pub months_observed: u32,
    /// Posted income over the observed months.
    pub total_income: Money,
    /// Spending over the observed months (outflows positive, net of refunds).
    pub total_spending: Money,
    /// `total_income / months_observed`; `None` with no months.
    pub avg_monthly_income: Option<Money>,
    /// `total_spending / months_observed`; `None` with no months.
    pub avg_monthly_spending: Option<Money>,
    /// `(income - spending) / income` as a RATIO (0.25 = 25%), rounded to 4
    /// dp; `None` when there is no positive income to divide by.
    pub savings_rate: Option<Decimal>,
}

/// Whether `t` is income that has posted ("never counted ahead of cash").
#[must_use]
pub const fn counts_as_posted_income(t: &Transaction) -> bool {
    counts_in_actual(t.status)
        && t.is_income()
        && !t.is_transfer
        && !t.is_held()
        && !t.is_carryover()
        && !t.is_matched_placeholder()
}

/// Whether `t` is settled spending (or a refund of it). `buffer_financed` holds
/// the full-price rows financed from the buffer, whose installments count
/// instead.
#[must_use]
pub fn counts_as_actual_spending(
    t: &Transaction,
    buffer_financed: &BTreeSet<TransactionId>,
) -> bool {
    let unclassified_inflow = t.amount.is_positive() && !t.is_triaged();
    counts_in_actual(t.status)
        && !t.is_carryover()
        && !t.is_transfer
        && !t.is_income()
        && !t.is_fund_draw
        && !t.is_matched_placeholder()
        && !t.is_held()
        && !unclassified_inflow
        && !buffer_financed.contains(&t.id)
}

/// Trailing cash flow over the months of `ledger` inside `window`; months
/// outside it are ignored.
#[must_use]
pub fn trailing_cash_flow(
    ledger: &[LedgerMonth],
    window: TrailingWindow,
    buffer_financed: &BTreeSet<TransactionId>,
) -> LedgerCashFlow {
    let mut months: HashSet<YearMonth> = HashSet::new();
    let mut income = Decimal::ZERO;
    let mut spending = Decimal::ZERO;
    for lm in ledger.iter().filter(|lm| window.contains(lm.month)) {
        months.insert(lm.month);
        for t in &lm.transactions {
            if counts_as_posted_income(t) {
                income += t.amount.as_decimal();
            } else if counts_as_actual_spending(t, buffer_financed) {
                // Expenses are negative (BUDGET-PLAID-SIGN-1): flip to a
                // positive outflow; a refund (positive) reduces spending.
                spending -= t.amount.as_decimal();
            }
        }
    }

    let months_observed = u32::try_from(months.len()).unwrap_or(u32::MAX);
    let average = |total: Decimal| {
        (months_observed > 0)
            .then(|| Money::from_decimal(total / Decimal::from(months_observed)).round_to_cents())
    };
    let savings_rate = (income > Decimal::ZERO).then(|| ((income - spending) / income).round_dp(4));

    LedgerCashFlow {
        window,
        months_observed,
        total_income: Money::from_decimal(income).round_to_cents(),
        total_spending: Money::from_decimal(spending).round_to_cents(),
        avg_monthly_income: average(income),
        avg_monthly_spending: average(spending),
        savings_rate,
    }
}

#[cfg(test)]
mod tests;
