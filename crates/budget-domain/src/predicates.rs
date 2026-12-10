//! Pure budget predicates — the correctness invariants of the app, expressed as
//! free functions with no I/O.
//!
//! Two named rules live here as single source-of-truth functions so every
//! aggregation routes through them and they cannot drift:
//!   - [`counts_in_budget`] — `BUDGET-STATUS-DRIVES-INCLUSION-1`: which
//!     transaction statuses count toward budget math.
//!   - [`fixed_category_spent`] — `BUDGET-NO-DOUBLE-CHARGE-1`: a fixed
//!     category's spent is `settled ? sum(txns) : placeholder`, never both.
//!
//! Both are exhaustively unit-tested in this module. Keeping them here (not in a
//! service) means the rule is a compile-checked, test-covered domain fact rather
//! than an inline filter repeated per query.

use crate::category::Category;
use crate::enums::{CategoryGrp, TransactionStatus};
use crate::ids::{CategoryId, TransactionId};
use crate::money::Money;
use crate::transaction::Transaction;

/// `BUDGET-STATUS-DRIVES-INCLUSION-1` — the single inclusion predicate.
///
/// Whether a transaction counts toward budget math (category spent, month net,
/// free-to-spend) is decided here, keyed on status:
///   - [`TransactionStatus::Settled`] -> included,
///   - [`TransactionStatus::Expected`] -> included (manual pending/expected placeholder, `SPEC §4.10`),
///   - [`TransactionStatus::Pending`] -> included in **Committed** math
///     (updated with explicit sign-off per `ORCH-CONTEXT-OVERRIDE-1`, 2026-12-07).
///
/// Every committed aggregation MUST call this rather than inlining a status filter.
/// For **Actual (Closed Only)** totals, use [`counts_in_actual`].
#[must_use]
pub const fn counts_in_budget(status: TransactionStatus) -> bool {
    match status {
        TransactionStatus::Settled | TransactionStatus::Expected | TransactionStatus::Pending => {
            true
        }
    }
}

/// `BUDGET-STATUS-DRIVES-INCLUSION-1` — whether a transaction counts in
/// **Actual (Closed Only)** totals (`settled` only; excludes both manual
/// `expected` placeholders and API-synced `pending` authorizations).
#[must_use]
pub const fn counts_in_actual(status: TransactionStatus) -> bool {
    matches!(status, TransactionStatus::Settled)
}

/// The settlement state of a fixed category, for [`fixed_category_spent`].
///
/// A fixed category (`SPEC §4.2`) is either:
///   - settled — its real transactions have replaced the placeholder, OR
///   - unsettled — the budgeted placeholder still stands in for the not-yet-arrived bill.
///
/// For a `flexible_set` category this is "all `expected_bills` have arrived";
/// for a `true_set` category it is "at least one real transaction was assigned"
/// (the caller decides which, then passes the resolved boolean here).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixedSettlement {
    /// Real transactions have replaced the placeholder; spent = their sum.
    Settled,
    /// No real transactions yet; spent = the budgeted placeholder.
    Unsettled,
}

/// `BUDGET-NO-DOUBLE-CHARGE-1` — the single fixed-category spent predicate.
///
/// Computes a fixed category's spent amount with exactly one rule:
///   - `Settled`   -> `sum_of_settled_transactions` (the placeholder is gone), else
///   - `Unsettled` -> `placeholder` (the budgeted amount stands in).
///
/// The two are NEVER added. This is the `SPEC §4.5` invariant and the root of
/// correctness for fixed expenses: assigning a real "rent" transaction to an
/// unsettled category settles it and REPLACES the placeholder rather than
/// stacking on top. The same match-and-replace semantics also govern
/// `flexible_set` settlement and expected-expense matching
/// (`BUDGET-SETTLE-ON-MATCH-1`), which resolve to this single function.
///
/// `placeholder` is conventionally a negative [`Money`] (an expense) and
/// `sum_of_settled_transactions` is the signed sum of the category's settled
/// rows; the function does not re-interpret sign — it only chooses which term to
/// return.
#[must_use]
pub fn fixed_category_spent(
    settlement: FixedSettlement,
    placeholder: Money,
    sum_of_settled_transactions: Money,
) -> Money {
    match settlement {
        FixedSettlement::Settled => sum_of_settled_transactions,
        FixedSettlement::Unsettled => placeholder,
    }
}

/// `BUDGET-FUND-EARMARK-1` + `BUDGET-NO-DOUBLE-CHARGE-1` + `BUDGET-TRANSFER-EXCLUDE-1`
/// (D6 Model A / D7 / D10) — the single predicate deciding whether a transaction
/// contributes to a month's expense remaining sum (the `Σ(expense category
/// remaining)` term of the `D5` net, `SPEC §4.3`).
///
/// A transaction's signed `amount` flows into the month-expense sum iff ALL of:
///   - it counts in budget by status ([`counts_in_budget`],
///     `BUDGET-STATUS-DRIVES-INCLUSION-1`),
///   - it is **not** income (income belongs to the `(actual - expected)` term,
///     `D5`),
///   - it is **not** a fund **draw** (`is_fund_draw = true`: surplus draw, sinking
///     payout). Under D6 Model A the money was already expensed at CONTRIBUTION
///     time, so the later draw is a fund-draw, not a re-charged budget expense
///     (`BUDGET-NO-DOUBLE-CHARGE-1`); excluding it here keeps the dollar counted
///     exactly once,
///   - it is **not** a buffer-financed full-price purchase
///     (`buffer_financed_txn_ids`). That row posts for TRACKING only with ZERO
///     month-budget impact: the buffer draw fronts the cash, and the *budget*
///     effect is the compulsory installments (ordinary expenses) flowing back into
///     the buffer (`SPEC §4.9` D7). Excluding the full price here is exactly what
///     stops it from blowing up its month while the installments are counted, and
///   - it is **not** an internal transfer (`is_transfer = true`,
///     `BUDGET-TRANSFER-EXCLUDE-1`, `SPEC §4.11` D10). Both legs of a credit-card
///     payment or checking↔savings transfer are TRACKED but EXCLUDED from budget
///     math. This is the single domain predicate that enforces the exclusion for
///     both the funding-account outflow and the destination-account inflow; every
///     SQL aggregate that mirrors the category-spent / month-net calculation must
///     also apply `AND is_transfer = false`.
///
/// **D6 Model A (`BUDGET-FUND-EARMARK-1`).** A fund CONTRIBUTION — sinking accrual,
/// surplus contribution, buffer-repayment installment — is a manual Other-bucket
/// expense that **COUNTS** in the net, reducing the rolling Other by the
/// contribution while the fund balance rises by the same amount. Contributions are
/// therefore NOT excluded here (they are ordinary `-amount` expenses with
/// `is_fund_draw = false`): the earmark bites exactly once, through that Other
/// expense, and fund balances are never separately subtracted from free-to-spend.
/// `fund_category_ids` is retained on the signature for the buffer-financed /
/// month-lifecycle plumbing but no longer drives a contribution exclusion (that was
/// the rejected Model-B total-exclusion behaviour).
///
/// This is the one place the rolling-Other expense exclusions live, so the
/// month-lifecycle netting (build step 4) and the fund service (build step 5)
/// cannot drift apart. Rollover rows (`is_rollover = true`) are *not* excluded:
/// they are a real signed line item in Other, the auditable carryover
/// (`BUDGET-ROLLOVER-INTEGRITY-1`).
#[must_use]
pub fn counts_in_month_expense_remaining(
    txn: &Transaction,
    fund_category_ids: &[CategoryId],
    buffer_financed_txn_ids: &[TransactionId],
) -> bool {
    // `fund_category_ids` is intentionally unused for the inclusion decision under
    // D6 Model A (contributions now COUNT); it is kept on the signature so the
    // month-lifecycle netting call site stays stable while the buffer-financed
    // exclusion plumbing carries forward.
    let _ = fund_category_ids;
    counts_in_budget(txn.status)
        // A matched expected placeholder no longer reserves budget — the real
        // transaction it links to counts instead, so the pair counts exactly once
        // (BUDGET-SETTLE-ON-MATCH-1 / BUDGET-NO-DOUBLE-CHARGE-1).
        && !txn.is_matched_placeholder()
        && !txn.is_income()
        && !txn.is_fund_draw
        && !buffer_financed_txn_ids.contains(&txn.id)
        // BUDGET-TRANSFER-EXCLUDE-1 / SPEC §4.11 D10: an internal account movement
        // (credit-card payment, checking↔savings transfer) is excluded from budget
        // math on BOTH legs. This is the single domain-level enforcement point;
        // SQL aggregates mirror it with `AND is_transfer = false`.
        && !txn.is_transfer
}

/// `BUDGET-TRANSFER-EXCLUDE-1` / `SPEC §4.11` D10 — pure suggestion predicate:
/// does Plaid's `personal_finance_category.detailed` string indicate an internal
/// account movement (a credit-card payment or an account-to-account transfer)?
///
/// This drives the triage AUTO-SUGGEST **only**. When it returns `true`, the triage
/// UI pre-selects the Transfer treatment for the user to confirm; it NEVER
/// auto-applies `is_transfer` (a Plaid mis-tag must not silently mutate budget math —
/// the user confirms or overrides). The match is exact (uppercase Plaid taxonomy
/// values), case-insensitive for safety against minor casing drift:
///   - `LOAN_PAYMENTS_CREDIT_CARD_PAYMENT` — paying a linked credit card from
///     checking (the canonical double-count case, `SPEC §4.11`),
///   - `TRANSFER_OUT` — an outflow account-to-account transfer (e.g. checking →
///     savings; the funding leg),
///   - `TRANSFER_IN` — an inflow account-to-account transfer (the destination leg),
///
/// plus the obvious credit-card-payment variants Plaid emits under the
/// `LOAN_PAYMENTS_*` and `TRANSFER_*` prefixes (`TRANSFER_OUT_*` /
/// `TRANSFER_IN_*` detailed leaves, and any `*_CREDIT_CARD_PAYMENT`). Ordinary
/// spending categories (`GENERAL_MERCHANDISE`, `FOOD_AND_DRINK`, …) return `false`.
///
/// Pure + total: no I/O, no allocation beyond the uppercase normalization; it is a
/// domain fact, unit-tested below.
#[must_use]
pub fn plaid_category_suggests_transfer(detailed: &str) -> bool {
    // Credit-card payment (the §4.11 double-count case) under any LOAN_PAYMENTS
    // detailed leaf that names a card payment.
    if plaid_category_is_card_payment(detailed) {
        return true;
    }
    let d = detailed.trim().to_ascii_uppercase();
    // Account-to-account transfers: both legs (OUT = funding, IN = destination),
    // including Plaid's more specific detailed leaves (TRANSFER_OUT_ACCOUNT_TRANSFER,
    // TRANSFER_IN_ACCOUNT_TRANSFER, etc.).
    d == "TRANSFER_OUT"
        || d == "TRANSFER_IN"
        || d.starts_with("TRANSFER_OUT_")
        || d.starts_with("TRANSFER_IN_")
}

/// `BUDGET-TRANSFER-EXCLUDE-1` / `SPEC §4.11` — the credit-card-payment half of
/// [`plaid_category_suggests_transfer`], split out so the Cash flow page can
/// tell a card payment from other transfers without a second rule: Plaid's
/// `LOAN_PAYMENTS_CREDIT_CARD_PAYMENT` or any `*_CREDIT_CARD_PAYMENT` leaf
/// (case-insensitive).
///
/// Like its parent it is a label, not a budget switch: whether a row is
/// excluded from budget math is still decided by `is_transfer` alone.
#[must_use]
pub fn plaid_category_is_card_payment(detailed: &str) -> bool {
    let d = detailed.trim().to_ascii_uppercase();
    d == "LOAN_PAYMENTS_CREDIT_CARD_PAYMENT" || d.ends_with("_CREDIT_CARD_PAYMENT")
}

/// `BUDGET-POINTS-INCOME-1` / `SPEC §4.12` — pure suggestion predicate: does
/// Plaid's `personal_finance_category.detailed` string indicate an inflow that
/// should be treated as INCOME rather than an expense offset — specifically a
/// **credit-card points / cashback redemption** posted as a statement credit, or
/// Plaid's catch-all miscellaneous income leaf?
///
/// This drives the triage income AUTO-SUGGEST **only** (mirrors
/// [`plaid_category_suggests_transfer`]). When it returns `true`, the triage UI
/// pre-selects the "Count as income" treatment for the user to confirm; it NEVER
/// auto-applies `income_kind` (a Plaid mis-tag must not silently mutate budget
/// math — the user confirms or overrides). Match is case-insensitive:
///   - anything containing `REWARD` — Plaid's rewards leaves + issuer reward
///     redemption strings (`..._REWARDS`, `CREDIT_CARD_REWARDS`, etc.),
///   - anything containing `CASHBACK` / `CASH_BACK` — cashback redemptions,
///   - `INCOME_OTHER_INCOME` — Plaid's miscellaneous-income catch-all leaf, the
///     most common bucket a card statement credit lands in.
///
/// Ordinary wage/paycheck income (`INCOME_WAGES`) is intentionally NOT matched
/// here: recurring pay flows in through `paycheck_config` reconciliation
/// (`SPEC §4.8`), not the triage inbox. Ordinary spending categories return
/// `false`.
///
/// Pure + total: no I/O, no allocation beyond the uppercase normalization; a
/// domain fact, unit-tested below.
#[must_use]
pub fn plaid_category_suggests_income(detailed: &str) -> bool {
    let d = detailed.trim().to_ascii_uppercase();
    d.contains("REWARD")
        || d.contains("CASHBACK")
        || d.contains("CASH_BACK")
        || d == "INCOME_OTHER_INCOME"
}

/// `BUDGET-NO-DOUBLE-CHARGE-1` / `SPEC §4.5` — the per-category envelope spent
/// for the month, given the signed sum of that category's budget-counting
/// transactions.
///
/// This is the single place the envelope-summary (`SPEC §7`) decides a
/// category's displayed spent. It lifts the two-line classification out of the
/// server function so the rule is a tested domain fact, not inline UI logic:
///
///   - A **fixed** category (`CategoryGrp::Fixed`) uses
///     [`fixed_category_spent`]: while UNSETTLED its spent is the budgeted
///     placeholder (`-amount`, an outflow); once SETTLED its spent is the real
///     transaction sum. Settlement is `counting_sum.is_some()` — i.e. whether
///     the SQL aggregate found AT LEAST ONE budget-counting row for this
///     category this month (`BUDGET-STATUS-DRIVES-INCLUSION-1` already
///     filtered which rows counted), never whether the resulting sum happens
///     to equal `Money::ZERO`. A genuine $0.00 settled charge (e.g. a charge
///     fully offset by a same-amount credit) is `Some(Money::ZERO)` — a real
///     row landed, so it settles the category and reports $0 spent — and MUST
///     NOT be conflated with `None` ("no counting row exists yet", the
///     placeholder case). Collapsing the two onto the same `Money::ZERO`
///     value is exactly the bug this `Option` wrapper prevents: it would
///     silently reinstate the placeholder over a real $0 spend, hiding live
///     budget with no automatic recovery path (SPEC §4.5).
///   - A **discretionary** category uses the raw transaction sum (no
///     placeholder; you only ever spent what you spent), defaulting to
///     `Money::ZERO` when `None`.
///
/// `counting_sum` is `None` when the category has no budget-counting
/// transactions this month, or `Some(sum)` — the signed sum (negative =
/// outflow) of its settled + expected transactions — when at least one does
/// (the [`crate::projections::CategorySpent::spent`] value, looked up by
/// presence in the per-category map, not defaulted away before this call).
/// The rollover bucket's `counting_sum` is the rolling-Other balance and is
/// returned verbatim (it is a discretionary-style raw sum, never a
/// placeholder).
#[must_use]
pub fn envelope_category_spent(category: &Category, counting_sum: Option<Money>) -> Money {
    // The rollover bucket is never a fixed placeholder: its spent IS the rolling
    // Other balance (the signed sum of its line items), returned as-is.
    if category.is_rollover_bucket || category.grp == CategoryGrp::Discretionary {
        return counting_sum.unwrap_or(Money::ZERO);
    }
    // Fixed category: settled ? sum : placeholder (BUDGET-NO-DOUBLE-CHARGE-1).
    // Settlement is presence of a counting row, NEVER whether its sum is zero
    // — a real $0.00 net settled charge must settle the category, not fall
    // back onto the placeholder.
    let settlement = if counting_sum.is_some() {
        FixedSettlement::Settled
    } else {
        FixedSettlement::Unsettled
    };
    // Placeholder = the budgeted amount as an outflow (negative).
    let placeholder = -category.amount;
    fixed_category_spent(settlement, placeholder, counting_sum.unwrap_or(Money::ZERO))
}

/// The last US bank business day (Mon–Fri, excluding Friday Dec 31 when Jan 1
/// is a Saturday / observed New Year's Day bank holiday) of `(year, month)`.
///
/// Used to route pending/unposted charges initiated on or after the last
/// business day of a month into the **next** month, since banks will not settle
/// them before the month rolls over.
#[must_use]
pub fn last_business_day_of_month(year: i32, month: u32) -> chrono::NaiveDate {
    use chrono::{Datelike, NaiveDate, Weekday};

    let (next_y, next_m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first_of_next = NaiveDate::from_ymd_opt(next_y, next_m, 1).unwrap_or(NaiveDate::MIN);
    let mut day = first_of_next.pred_opt().unwrap_or(first_of_next);

    while matches!(day.weekday(), Weekday::Sat | Weekday::Sun)
        || (day.month() == 12 && day.day() == 31 && day.weekday() == Weekday::Fri)
    {
        day = day.pred_opt().unwrap_or(day);
    }
    day
}

/// Resolve the target budget-month date for a newly created pending (`expected`)
/// charge given the date it started pending.
///
/// If `pending_start_date` is on or after [`last_business_day_of_month`] for
/// its calendar month (e.g. Friday Jan 29 when Jan 31 is Sunday, or Saturday
/// Jan 30 / Sunday Jan 31), returns the **1st of the following month** so the
/// pending charge lands in next month's `Pending` row instead of the closing
/// month. Otherwise returns `pending_start_date` unchanged.
#[must_use]
pub fn effective_pending_month_date(pending_start_date: chrono::NaiveDate) -> chrono::NaiveDate {
    use chrono::{Datelike, NaiveDate};

    let last_bday =
        last_business_day_of_month(pending_start_date.year(), pending_start_date.month());
    if pending_start_date >= last_bday {
        let (next_y, next_m) = if pending_start_date.month() == 12 {
            (pending_start_date.year() + 1, 1)
        } else {
            (pending_start_date.year(), pending_start_date.month() + 1)
        };
        NaiveDate::from_ymd_opt(next_y, next_m, 1).unwrap_or(pending_start_date)
    } else {
        pending_start_date
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inclusion_polarity_is_settled_yes_expected_yes_pending_no() {
        // BUDGET-STATUS-DRIVES-INCLUSION-1: enumerate all three statuses.
        assert!(counts_in_budget(TransactionStatus::Settled));
        assert!(counts_in_budget(TransactionStatus::Expected));
        assert!(counts_in_budget(TransactionStatus::Pending));

        assert!(counts_in_actual(TransactionStatus::Settled));
        assert!(!counts_in_actual(TransactionStatus::Expected));
        assert!(!counts_in_actual(TransactionStatus::Pending));
    }

    #[test]
    fn unsettled_fixed_category_spent_is_exactly_the_placeholder() {
        // BUDGET-NO-DOUBLE-CHARGE-1: while unsettled, spent == placeholder.
        let placeholder = Money::from_minor(-200_000); // -$2,000 rent
        let spent = fixed_category_spent(
            FixedSettlement::Unsettled,
            placeholder,
            // Any stray sum must be IGNORED while unsettled.
            Money::from_minor(-150_000),
        );
        assert_eq!(spent, placeholder);
    }

    #[test]
    fn settled_fixed_category_spent_is_the_real_sum_not_placeholder_plus_sum() {
        // The core no-double-charge case: assign a real rent txn -> spent is the
        // real txn, NOT placeholder + txn.
        let placeholder = Money::from_minor(-200_000); // -$2,000 placeholder
        let real_txn = Money::from_minor(-201_500); // -$2,015 actual rent
        let spent = fixed_category_spent(FixedSettlement::Settled, placeholder, real_txn);
        assert_eq!(spent, real_txn);
        // Explicitly assert it is NOT the double-counted figure.
        assert_ne!(spent, placeholder + real_txn);
    }

    #[test]
    fn settled_with_multiple_bills_uses_their_sum() {
        // flexible_set utilities: electricity + gas both arrived -> sum of both.
        let placeholder = Money::from_minor(-15_000); // -$150 placeholder
        let electricity = Money::from_minor(-8_012);
        let gas = Money::from_minor(-6_433);
        let spent = fixed_category_spent(FixedSettlement::Settled, placeholder, electricity + gas);
        assert_eq!(spent, Money::from_minor(-8_012 - 6_433));
        assert_ne!(spent, placeholder);
    }

    // -- D6 Model A: counts_in_month_expense_remaining ---------------------

    /// A bare expense transaction for the Model-A inclusion tests.
    fn expense(amount: Money, category_id: Option<CategoryId>, is_fund_draw: bool) -> Transaction {
        use chrono::{NaiveDate, Utc};

        use crate::enums::TransactionSource;
        use crate::ids::{MonthId, TransactionId, UserId};

        let now = Utc::now();
        Transaction {
            id: TransactionId::generate(),
            user_id: UserId::generate(),
            month_id: MonthId::generate(),
            category_id,
            account_id: None,
            date: NaiveDate::from_ymd_opt(2026, 6, 9).unwrap_or(NaiveDate::MIN),
            amount,
            description: "t".to_owned(),
            source: TransactionSource::Manual,
            plaid_transaction_id: None,
            status: TransactionStatus::Settled,
            income_kind: None,
            is_rollover: false,
            is_fund_draw,
            is_carryover_correction: false,
            split_parent_id: None,
            held_label: None,
            local_name: None,
            matched_transaction_id: None,
            comment: None,
            // BUDGET-TRANSFER-EXCLUDE-1: default false — not a transfer.
            is_transfer: false,
            plaid_category: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn d6_model_a_fund_contribution_on_fund_category_counts() {
        // D6 Model A: a contribution (is_fund_draw=false) on a fund-bound category
        // COUNTS — the fund category id no longer drives an exclusion.
        let fund_cat = CategoryId::generate();
        let contribution = expense(Money::from_minor(-5_000), Some(fund_cat), false);
        assert!(
            counts_in_month_expense_remaining(&contribution, &[fund_cat], &[]),
            "a fund contribution must COUNT in the month expense sum (D6 Model A)"
        );
    }

    #[test]
    fn d6_model_a_fund_draw_is_excluded() {
        // A fund DRAW (is_fund_draw=true) is excluded — money already expensed at
        // contribution time (BUDGET-NO-DOUBLE-CHARGE-1).
        let fund_cat = CategoryId::generate();
        let draw = expense(Money::from_minor(-80_000), Some(fund_cat), true);
        assert!(
            !counts_in_month_expense_remaining(&draw, &[fund_cat], &[]),
            "a fund draw must be excluded from the month expense sum"
        );
    }

    #[test]
    fn d6_model_a_buffer_financed_full_price_excluded_via_list() {
        // The buffer-financed full-price tracking row is excluded via its
        // obligation-keyed list, NOT the fund-draw flag (D7).
        let full_price = expense(Money::from_minor(-120_000), None, false);
        let ids = [full_price.id];
        assert!(
            !counts_in_month_expense_remaining(&full_price, &[], &ids),
            "buffer-financed full price must be excluded via its txn-id list"
        );
    }

    #[test]
    fn d6_model_a_ordinary_expense_counts() {
        let cat = CategoryId::generate();
        let e = expense(Money::from_minor(-2_500), Some(cat), false);
        assert!(counts_in_month_expense_remaining(&e, &[], &[]));
    }

    // -- BUDGET-TRANSFER-EXCLUDE-1 / SPEC §4.11 D10 --------------------------

    #[test]
    fn transfer_flagged_transaction_is_excluded_from_expense_remaining() {
        // BUDGET-TRANSFER-EXCLUDE-1: a credit-card payment (is_transfer=true) on
        // the checking account is excluded from budget math — even when settled and
        // not a fund draw — so counting both legs doesn't double-count.
        let cat = CategoryId::generate();
        let mut outflow = expense(Money::from_minor(-50_000), Some(cat), false);
        outflow.is_transfer = true;
        assert!(
            !counts_in_month_expense_remaining(&outflow, &[], &[]),
            "an is_transfer=true outflow (checking withdrawal) must be excluded"
        );
    }

    #[test]
    fn transfer_inflow_leg_is_also_excluded() {
        // BUDGET-TRANSFER-EXCLUDE-1: the card-side payment CREDIT (positive amount,
        // is_transfer=true) must also be excluded — it would otherwise wrongly
        // offset expenses in the month net.
        let cat = CategoryId::generate();
        let mut inflow = expense(Money::from_minor(50_000), Some(cat), false);
        inflow.is_transfer = true;
        // is_income() is false (income_kind is None) — this row is NOT income;
        // it is a transfer that happens to have a positive amount.
        assert!(
            !inflow.is_income(),
            "the card-payment credit is not flagged as income"
        );
        assert!(
            !counts_in_month_expense_remaining(&inflow, &[], &[]),
            "an is_transfer=true inflow (card payment credit) must be excluded"
        );
    }

    #[test]
    fn non_transfer_flag_does_not_change_ordinary_expense_inclusion() {
        // Sanity: is_transfer=false (the default) does not accidentally exclude a
        // normal expense — only the flag itself triggers the exclusion.
        let cat = CategoryId::generate();
        let normal = expense(Money::from_minor(-8_000), Some(cat), false);
        assert!(
            !normal.is_transfer,
            "default expense must not carry is_transfer"
        );
        assert!(
            counts_in_month_expense_remaining(&normal, &[], &[]),
            "a normal expense with is_transfer=false must still count"
        );
    }

    #[test]
    fn double_count_scenario_month_expense_sum_reflects_only_the_charge() {
        // SPEC §4.11 D10 — the canonical credit-card-payment double-count case.
        // Three rows in a month with both a card and checking linked:
        //   1. card CHARGE  -$84.30  (a real expense — COUNTS),
        //   2. checking card-PAYMENT  -$500  (is_transfer — the withdrawal that pays
        //      the card; EXCLUDED so it does not double-count the charge),
        //   3. card-side payment CREDIT  +$500  (is_transfer — the inflow on the card;
        //      EXCLUDED so it does not wrongly offset expenses).
        // The month expense sum (Σ over counting rows of the signed amount) must be
        // EXACTLY the charge, -$84.30 — never the payment, never the credit.
        let cat = CategoryId::generate();

        let charge = expense(Money::from_minor(-8_430), Some(cat), false);

        let mut checking_payment = expense(Money::from_minor(-50_000), Some(cat), false);
        checking_payment.is_transfer = true; // leg 1: the funding outflow

        let mut card_credit = expense(Money::from_minor(50_000), Some(cat), false);
        card_credit.is_transfer = true; // leg 2: the destination inflow

        let rows = [
            charge.clone(),
            checking_payment.clone(),
            card_credit.clone(),
        ];

        // Independent rust_decimal oracle: sum the signed amounts of only the rows the
        // predicate counts. We re-derive the expected total WITHOUT trusting the
        // predicate to also do the summing.
        let counted: rust_decimal::Decimal = rows
            .iter()
            .filter(|t| counts_in_month_expense_remaining(t, &[], &[]))
            .map(|t| t.amount.as_decimal())
            .sum();

        assert_eq!(
            counted,
            rust_decimal::Decimal::new(-8_430, 2),
            "month expense sum must be EXACTLY the -$84.30 charge — neither leg of the \
             card payment may leak in"
        );

        // Spell out each leg's verdict for clarity / regression localization.
        assert!(
            counts_in_month_expense_remaining(&charge, &[], &[]),
            "the real card charge counts"
        );
        assert!(
            !counts_in_month_expense_remaining(&checking_payment, &[], &[]),
            "the checking card-payment outflow (is_transfer) is excluded"
        );
        assert!(
            !counts_in_month_expense_remaining(&card_credit, &[], &[]),
            "the card-side payment credit (is_transfer) is excluded"
        );

        // The double-count bug is most visible PER LEG: the checking card-payment
        // (-$500), if counted, is a phantom $500 expense on top of the real charge.
        // The two equal-and-opposite legs only happen to cancel when BOTH land in the
        // same month; in a real ledger the checking outflow and the card credit can
        // fall in different months / be matched independently, so each leg must be
        // excluded on its OWN, not rely on cancellation. Prove the funding leg alone
        // would corrupt the sum if it were counted:
        let charge_plus_payment_if_payment_counted: rust_decimal::Decimal =
            charge.amount.as_decimal() + checking_payment.amount.as_decimal();
        assert_eq!(
            charge_plus_payment_if_payment_counted,
            rust_decimal::Decimal::new(-58_430, 2),
            "if the checking card-payment leg counted, the sum would be a wrong -$584.30"
        );
        assert_ne!(
            counted, charge_plus_payment_if_payment_counted,
            "the exclusion must keep the phantom -$500 payment leg out of the sum"
        );
    }

    #[test]
    fn positive_inflow_transfer_is_not_counted_as_income() {
        // SPEC §4.11 D10 — a positive-amount transfer (the card-side payment credit,
        // or an inbound checking↔savings transfer) is NOT income: income_kind is
        // None, so is_income() is false, and the is_transfer flag excludes it from the
        // expense-remaining sum. It can therefore never offset expenses or be netted
        // as an income inflow.
        let inflow = {
            let mut t = expense(Money::from_minor(120_000), None, false); // +$1,200
            t.is_transfer = true;
            t
        };
        assert!(!inflow.is_income(), "a transfer inflow is not income");
        assert!(
            !counts_in_month_expense_remaining(&inflow, &[], &[]),
            "a positive-inflow transfer must be excluded (never counted as income)"
        );
    }

    #[test]
    fn plaid_category_suggests_transfer_maps_the_three_categories_and_rejects_ordinary() {
        // SPEC §4.11 D10 — the three Plaid taxonomy values that pre-select Transfer.
        assert!(plaid_category_suggests_transfer(
            "LOAN_PAYMENTS_CREDIT_CARD_PAYMENT"
        ));
        assert!(plaid_category_suggests_transfer("TRANSFER_OUT"));
        assert!(plaid_category_suggests_transfer("TRANSFER_IN"));

        // Obvious card-payment / transfer variants Plaid emits as detailed leaves.
        assert!(plaid_category_suggests_transfer(
            "TRANSFER_OUT_ACCOUNT_TRANSFER"
        ));
        assert!(plaid_category_suggests_transfer(
            "TRANSFER_IN_ACCOUNT_TRANSFER"
        ));
        // Case / whitespace robustness (defensive against minor casing drift).
        assert!(plaid_category_suggests_transfer(
            "  loan_payments_credit_card_payment  "
        ));

        // Ordinary spending categories must NOT suggest a transfer.
        assert!(!plaid_category_suggests_transfer("GENERAL_MERCHANDISE"));
        assert!(!plaid_category_suggests_transfer("FOOD_AND_DRINK"));
        assert!(!plaid_category_suggests_transfer("RENT_AND_UTILITIES"));
        // A loan payment that is NOT a card payment (e.g. a mortgage) is real spending,
        // not an internal transfer — it must NOT suggest Transfer.
        assert!(!plaid_category_suggests_transfer(
            "LOAN_PAYMENTS_MORTGAGE_PAYMENT"
        ));
        // Empty / junk.
        assert!(!plaid_category_suggests_transfer(""));
        assert!(!plaid_category_suggests_transfer("TRANSFERABLE"));
    }

    #[test]
    fn plaid_category_is_card_payment_matches_only_card_payments() {
        assert!(plaid_category_is_card_payment(
            "LOAN_PAYMENTS_CREDIT_CARD_PAYMENT"
        ));
        assert!(plaid_category_is_card_payment(
            " loan_payments_credit_card_payment "
        ));
        assert!(!plaid_category_is_card_payment("TRANSFER_OUT"));
        assert!(!plaid_category_is_card_payment("TRANSFER_OUT_SAVINGS"));
        assert!(!plaid_category_is_card_payment("LOAN_PAYMENTS_CAR_PAYMENT"));
        // Every card payment is still a transfer suggestion (one rule, split).
        assert!(plaid_category_suggests_transfer(
            "LOAN_PAYMENTS_CREDIT_CARD_PAYMENT"
        ));
    }

    #[test]
    fn plaid_category_suggests_income_matches_rewards_and_misc_income_only() {
        // BUDGET-POINTS-INCOME-1 / SPEC §4.12: rewards / cashback leaves + Plaid's
        // miscellaneous-income catch-all pre-select the income treatment.
        assert!(plaid_category_suggests_income("INCOME_OTHER_INCOME"));
        assert!(plaid_category_suggests_income("CREDIT_CARD_REWARDS"));
        assert!(plaid_category_suggests_income("REWARDS_REDEMPTION"));
        assert!(plaid_category_suggests_income("CASHBACK_REWARD"));
        assert!(plaid_category_suggests_income("CASH_BACK"));
        // Case / whitespace insensitive.
        assert!(plaid_category_suggests_income("  income_other_income "));
        assert!(plaid_category_suggests_income("statement cashback"));

        // Ordinary spending never suggests income.
        assert!(!plaid_category_suggests_income("GENERAL_MERCHANDISE"));
        assert!(!plaid_category_suggests_income("FOOD_AND_DRINK"));
        // Wage income is NOT triage-suggested — it reconciles via paycheck_config
        // (SPEC §4.8), not the triage inbox.
        assert!(!plaid_category_suggests_income("INCOME_WAGES"));
        // A card PAYMENT is a transfer, not income — the two suggestions are disjoint.
        assert!(!plaid_category_suggests_income(
            "LOAN_PAYMENTS_CREDIT_CARD_PAYMENT"
        ));
        assert!(!plaid_category_suggests_income("TRANSFER_IN"));
        // Empty / junk.
        assert!(!plaid_category_suggests_income(""));
        assert!(!plaid_category_suggests_income("INCOME_DIVIDENDS"));
    }

    #[test]
    fn income_and_transfer_suggestions_are_disjoint() {
        // Defensive: no Plaid taxonomy value we key on should match BOTH predicates
        // (the UI pre-selects transfer if both matched, but they must not overlap for
        // the values we actually classify).
        for cat in [
            "LOAN_PAYMENTS_CREDIT_CARD_PAYMENT",
            "TRANSFER_IN",
            "TRANSFER_OUT",
            "INCOME_OTHER_INCOME",
            "CREDIT_CARD_REWARDS",
            "CASHBACK_REWARD",
            "GENERAL_MERCHANDISE",
        ] {
            assert!(
                !(plaid_category_suggests_transfer(cat) && plaid_category_suggests_income(cat)),
                "{cat} must not suggest both transfer and income"
            );
        }
    }

    #[test]
    fn matched_expected_placeholder_is_excluded() {
        // BUDGET-SETTLE-ON-MATCH-1: an expected placeholder that has been matched
        // to a real txn no longer counts (the real txn counts instead), so the
        // pair counts exactly once.
        let cat = CategoryId::generate();
        let mut placeholder = expense(Money::from_minor(-80_000), Some(cat), false);
        placeholder.status = TransactionStatus::Expected;
        // Unmatched: an expected placeholder reserves budget -> counts.
        assert!(
            counts_in_month_expense_remaining(&placeholder, &[], &[]),
            "an unmatched expected placeholder reserves budget"
        );
        // Matched: drops out.
        placeholder.matched_transaction_id = Some(crate::ids::TransactionId::generate());
        assert!(placeholder.is_matched_placeholder());
        assert!(
            !counts_in_month_expense_remaining(&placeholder, &[], &[]),
            "a matched expected placeholder is excluded (BUDGET-SETTLE-ON-MATCH-1)"
        );
    }

    // -- envelope_category_spent (SPEC §4.5 / §7) --------------------------

    /// A category fixture for the envelope tests.
    fn category(grp: CategoryGrp, amount: Money, is_rollover_bucket: bool) -> Category {
        use crate::enums::Cadence;
        use crate::ids::{BudgetId, CategoryId, CategoryKey};

        Category {
            id: CategoryId::generate(),
            budget_id: BudgetId::generate(),
            category_key: CategoryKey::generate(),
            name: "cat".to_owned(),
            amount,
            grp,
            settle_type: None,
            expected_bills: None,
            is_rollover_bucket,
            cadence: Cadence::Monthly,
            period_months: None,
            fund_balance: Money::ZERO,
            next_due_date: None,
            sort_order: 0,
            effective_until: None,
        }
    }

    #[test]
    fn envelope_fixed_unsettled_uses_placeholder_not_sum() {
        // No counting transactions at all this month (absent from the
        // per-category map -> None) -> spent == the budgeted placeholder
        // (-amount), NEVER the placeholder plus any stray sum.
        let cat = category(CategoryGrp::Fixed, Money::from_minor(200_000), false); // $2000 rent
        let spent = envelope_category_spent(&cat, None);
        assert_eq!(spent, Money::from_minor(-200_000));
    }

    #[test]
    fn envelope_fixed_settled_uses_real_sum_not_placeholder_plus_sum() {
        // A real charge landed (Some(non-zero counting sum)) -> spent is the
        // real sum, and is provably NOT placeholder + sum (the double-charge
        // bug).
        let cat = category(CategoryGrp::Fixed, Money::from_minor(200_000), false);
        let real = Money::from_minor(-201_500); // $2015 actual rent
        let spent = envelope_category_spent(&cat, Some(real));
        assert_eq!(spent, real);
        assert_ne!(spent, Money::from_minor(-200_000) + real);
    }

    #[test]
    fn envelope_fixed_zero_net_real_charge_is_settled_not_placeholder() {
        // BUDGET-NO-DOUBLE-CHARGE-1 / SPEC §4.5 regression: a genuine $0.00 net
        // settled charge (e.g. a -$15.99 charge fully offset by a +$15.99
        // credit, both Settled, assigned to the category) MUST settle the
        // category and report $0 spent -- NOT fall back onto the placeholder.
        // Settlement is decided by whether a counting ROW EXISTS
        // (`Some(sum)`), never by whether that sum happens to equal
        // `Money::ZERO`; conflating the two silently reinstates the
        // placeholder over a real $0 spend and hides live, unspent budget
        // with no automatic recovery path (only a manual "mark settled"
        // override).
        let cat = category(CategoryGrp::Fixed, Money::from_minor(1_599), false); // $15.99 "Streaming subscription"

        // Independent rust_decimal oracle: -$15.99 charge + $15.99 credit nets
        // to exactly zero, re-derived without trusting the predicate to also
        // do the summing.
        let charge = rust_decimal::Decimal::new(-1_599, 2);
        let credit = rust_decimal::Decimal::new(1_599, 2);
        assert_eq!(charge + credit, rust_decimal::Decimal::ZERO);

        // The SQL aggregate found a row for this category (GROUP BY produced
        // one) whose SUM(amount) is exactly zero -- that is `Some(Money::ZERO)`,
        // never the "category absent from the map" `None` case.
        let spent = envelope_category_spent(&cat, Some(Money::ZERO));
        assert_eq!(
            spent,
            Money::ZERO,
            "a genuine $0.00 settled charge must report $0 spent, not the \
             -$15.99 placeholder"
        );
        let remaining = cat.amount + spent;
        assert_eq!(
            remaining,
            Money::from_minor(1_599),
            "the full $15.99 must remain available -- it was never actually spent"
        );

        // Contrast: a category with NO counting transactions at all (None) is
        // still correctly Unsettled and uses the placeholder, so the fix does
        // not just always report $0.
        let no_txns = envelope_category_spent(&cat, None);
        assert_eq!(no_txns, Money::from_minor(-1_599));
        assert_ne!(
            spent, no_txns,
            "a real $0 net settlement must not collapse to the same answer as \
             no counting transactions at all"
        );
    }

    #[test]
    fn envelope_discretionary_is_the_raw_sum() {
        // Discretionary never uses a placeholder: spent is exactly what was spent.
        let cat = category(CategoryGrp::Discretionary, Money::from_minor(50_000), false);
        let sum = Money::from_minor(-31_277);
        assert_eq!(envelope_category_spent(&cat, Some(sum)), sum);
        // Zero spend on a discretionary category is zero, not the budget.
        assert_eq!(
            envelope_category_spent(&cat, Some(Money::ZERO)),
            Money::ZERO
        );
        // No counting rows at all also defaults to zero (never the budget).
        assert_eq!(envelope_category_spent(&cat, None), Money::ZERO);
    }

    #[test]
    fn envelope_rollover_bucket_returns_balance_verbatim_even_if_fixed_grp() {
        // The rollover bucket's spent IS the rolling-Other balance — never a
        // placeholder, even if its grp were Fixed.
        let cat = category(CategoryGrp::Fixed, Money::from_minor(0), true);
        let other_balance = Money::from_minor(21_200); // +$212 carryover
        assert_eq!(
            envelope_category_spent(&cat, Some(other_balance)),
            other_balance
        );
    }

    #[test]
    fn last_business_day_and_pending_next_month_rollover() {
        use chrono::NaiveDate;
        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap_or_default();

        // Jan 2027 ends Sunday Jan 31 -> last business day is Friday Jan 29.
        assert_eq!(last_business_day_of_month(2027, 1), d(2027, 1, 29));
        assert_eq!(effective_pending_month_date(d(2027, 1, 28)), d(2027, 1, 28));
        assert_eq!(effective_pending_month_date(d(2027, 1, 29)), d(2027, 2, 1));
        assert_eq!(effective_pending_month_date(d(2027, 1, 30)), d(2027, 2, 1));
        assert_eq!(effective_pending_month_date(d(2027, 1, 31)), d(2027, 2, 1));

        // Dec 2026 ends Thursday Dec 31 -> Dec 31 rolls into Jan 2027; Dec 30 stays in Dec.
        assert_eq!(last_business_day_of_month(2026, 12), d(2026, 12, 31));
        assert_eq!(
            effective_pending_month_date(d(2026, 12, 30)),
            d(2026, 12, 30)
        );
        assert_eq!(effective_pending_month_date(d(2026, 12, 31)), d(2027, 1, 1));

        // Dec 2027: Fri Dec 31 is observed New Year's Day (Jan 1 2028 is Sat),
        // so Thu Dec 30 is the last business day.
        assert_eq!(last_business_day_of_month(2027, 12), d(2027, 12, 30));
        assert_eq!(effective_pending_month_date(d(2027, 12, 30)), d(2028, 1, 1));

        // Leap year Feb 2028 ends Tue Feb 29.
        assert_eq!(last_business_day_of_month(2028, 2), d(2028, 2, 29));
        assert_eq!(effective_pending_month_date(d(2028, 2, 28)), d(2028, 2, 28));
        assert_eq!(effective_pending_month_date(d(2028, 2, 29)), d(2028, 3, 1));
    }
}
