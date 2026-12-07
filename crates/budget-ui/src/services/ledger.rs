//! Month-ledger + envelope-summary server functions — the BACKEND-2 read side
//! of the month ledger (`SPEC §7`, `§4.3`, `§4.5`, `§4.2`, `BUDGET-AUTH-GATE-1`,
//! `RUST-DIOXUS-9`).
//!
//! Two gated, read-only server functions, each extracting the authenticated user
//! FIRST (`BUDGET-AUTH-GATE-1`) and scoping every query to that user:
//!
//!   - [`get_month_ledger`] — the daily ledger (`SPEC §7`): one entry per day
//!     that has expense activity, each carrying the day's total expense AND its
//!     individual transactions (so the UI can render the day rows + the grouped
//!     child table). Income rows and the system rollover row are excluded from a
//!     day's *expense* total but the transactions themselves are returned with
//!     flags so the UI can present them.
//!   - [`get_envelope_summary`] — the collapsible envelope-summary header
//!     (`SPEC §7`): per-category budgeted / spent / remaining (settled ? sum :
//!     placeholder, `BUDGET-NO-DOUBLE-CHARGE-1`) plus the rolling-Other balance
//!     (`SPEC §4.3`).
//!
//! ## Money representation (`BUDGET-MONEY-1`)
//!
//! Every monetary field on these DTOs is [`budget_domain::Money`] — a newtype
//! over `rust_decimal::Decimal`. The Decimal is the source of truth and crosses
//! the wire intact (serde-transparent, exact). The UI converts to `f64` ONLY at
//! the chorale `CellValue::Float` accessor boundary for display/aggregation; no
//! float is computed or stored here. (This is the deliberate divergence from the
//! older B4 [`super::month_view`] DTOs, which pre-format to display strings; the
//! ledger keeps Decimal end-to-end so chorale can aggregate day/category
//! subtotals itself.)
//!
//! ## Aggregation rules applied here
//!
//! - `BUDGET-STATUS-DRIVES-INCLUSION-1` — only settled + expected transactions
//!   count toward spent / day totals; `pending` is excluded
//!   (`budget_domain::counts_in_budget`).
//! - `BUDGET-NO-DOUBLE-CHARGE-1` — fixed-category spent =
//!   `settled ? sum : placeholder`, via `budget_domain::envelope_category_spent`.
//! - `BUDGET-SETTLE-ON-MATCH-1` — a matched expected placeholder is excluded from
//!   budget math (the real transaction counts instead), so a matched/real pair
//!   counts exactly once.

use budget_domain::Money;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// DTOs (compile on both targets — WASM-clean; Money is Decimal-backed)
// ---------------------------------------------------------------------------

/// The full daily ledger for one month (`SPEC §7`).
///
/// One [`DayLedgerDto`] per day that has at least one transaction, ordered by
/// date ascending. `month_total_expense` is the sum of every day's
/// `total_expense` — the month's total expense, the figure the chorale day-total
/// column aggregates up to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonthLedgerDto {
    /// Calendar year of this month.
    pub year: i32,
    /// Calendar month (1-12).
    pub month: i32,
    /// `true` if the month record exists in the DB (lazy-init has run). When
    /// `false` the `days` list is empty and the UI should prompt navigation to a
    /// current month.
    pub month_exists: bool,
    /// One entry per day with activity, ascending by date.
    pub days: Vec<DayLedgerDto>,
    /// Sum of every day's `total_expense` (signed; negative = net outflow). Equal
    /// to `Σ days[].total_expense` by construction — the month's expense total.
    pub month_total_expense: Money,
}

/// One day's ledger row (`SPEC §7`): the day's total expense plus its
/// individual transactions for the drill-down child table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayLedgerDto {
    /// The day (ISO `YYYY-MM-DD`).
    pub date: String,
    /// The day's total EXPENSE (signed; negative = outflow), the sum of this
    /// day's budget-counting, non-income, non-rollover transaction amounts. This
    /// is what the day row displays; income / rollover rows are present in
    /// `transactions` but excluded from this total (`SPEC §7`: the day row is the
    /// "when did I spend" view).
    pub total_expense: Money,
    /// The day's transactions (every status), for the grouped child table.
    pub transactions: Vec<LedgerTransactionDto>,
}

/// One transaction in a day's child table (`SPEC §7`). The two inline-editable
/// fields (`category` / `comment`) are carried as the current value; the UI
/// edits them via separate mutation server functions (a later phase).
///
/// The four boolean fields are independent display facts the UI renders/filters
/// on (uncategorized affordance, rollover/income styling, budget-counting),
/// not a state machine — so the `struct_excessive_bools` lint is allowed here.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerTransactionDto {
    /// Stable transaction id (the edit/mutation target).
    pub id: String,
    /// Transaction date (ISO `YYYY-MM-DD`).
    pub date: String,
    /// Assigned category id (`None` = uncategorized — should not appear in the
    /// ledger normally, but surfaced rather than hidden).
    pub category_id: Option<String>,
    /// Assigned category display name; `None` when uncategorized.
    pub category_name: Option<String>,
    /// `true` when no category is assigned (`category_id IS NULL`) — the inline
    /// category dropdown still needs to render for these.
    pub uncategorized: bool,
    /// Signed amount (`Money`; negative = expense, positive = inflow).
    pub amount: Money,
    /// Plaid / merchant description (read-only).
    pub description: String,
    /// User free-text note (`transactions.comment`); `None` = no note.
    pub comment: Option<String>,
    /// Settlement status as a lowercase label ("settled" / "expected" /
    /// "pending"). The UI filters/sorts on it (`SPEC §7`).
    pub status: String,
    /// `true` for the system-generated rollover line item (read-only, not an
    /// expense of the day).
    pub is_rollover: bool,
    /// `true` for an income inflow row.
    pub is_income: bool,
    /// `true` when this counts toward budget math
    /// (`BUDGET-STATUS-DRIVES-INCLUSION-1`): settled/expected and not a matched
    /// placeholder. The day total only sums rows for which this is `true` AND
    /// which are not income/rollover.
    pub counts_in_budget: bool,
    /// `true` for an internal account movement (credit-card payment,
    /// checking-to-savings transfer) — `BUDGET-TRANSFER-EXCLUDE-1` /
    /// `SPEC §4.11` D10. Tracked and displayed with distinct styling but EXCLUDED
    /// from the day total and all budget math; the exclusion is enforced server-side
    /// via `counts_in_month_expense_remaining`. This flag drives the ledger's
    /// "Transfer" presentation badge so the row reads as tracked-but-not-counted.
    pub is_transfer: bool,
}

/// The envelope-summary header for one month (`SPEC §7`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvelopeSummaryDto {
    /// Calendar year.
    pub year: i32,
    /// Calendar month (1-12).
    pub month: i32,
    /// `true` if the month record exists (lazy-init has run).
    pub month_exists: bool,
    /// `true` while the month is open.
    pub is_open: bool,
    /// One row per category in `sort_order`.
    pub categories: Vec<EnvelopeCategoryDto>,
    /// The rolling "Other" balance (`SPEC §4.3`): the rollover bucket category's
    /// spent (prior-month carryover plus any in-month Other entries). Signed.
    pub rolling_other: Money,
    /// Expected monthly budgeted income from `PaycheckConfig` (`SPEC §4.8`).
    pub expected_income: Money,
    /// Settled/expected budgeted paycheck inflows received so far this month
    /// (`IncomeKind::Budgeted`).
    pub budgeted_income_actual: Money,
    /// Settled/expected unplanned inflows received this month (`IncomeKind::New`,
    /// e.g. cashback/points).
    pub new_income_actual: Money,
    /// Effective month income (`max(expected_income, budgeted_income_actual) +
    /// new_income_actual`) — reconciles paychecks against expected income without
    /// double-counting.
    pub effective_income: Money,
    /// Signed sum of CLOSED (`settled`) counted expenses + rollover only
    /// (excludes unsettled assumed fixed placeholders and unposted `expected` /
    /// `pending` charges; negative = outflow).
    pub actual_spent: Money,
    /// `effective_income + actual_spent` — remaining cashflow based strictly on
    /// closed/settled transactions so far.
    pub actual_remaining: Money,
    /// Signed sum of open unposted (`expected`, unmatched) pending expenses
    /// committed by the user (e.g., pasted Amazon orders; negative = outflow).
    pub pending_expenses: Money,
    /// Signed sum of ALL committed expenses: `actual_spent + pending_expenses +
    /// unsettled assumed fixed-category placeholders` (negative = outflow;
    /// excludes transfers, fund draws, and buffer-financed purchases;
    /// `BUDGET-NO-DOUBLE-CHARGE-1`).
    pub month_expenses: Money,
    /// `effective_income + month_expenses` — Committed Remainder (exact Decimal;
    /// positive = remaining to spend, negative = deficit).
    pub income_minus_expenses: Money,
}

/// One category's envelope row (`SPEC §7`): budgeted / spent / remaining.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvelopeCategoryDto {
    /// Category id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Budgeted amount (positive).
    pub budgeted: Money,
    /// Spent this month (signed; negative = outflow), per
    /// `BUDGET-NO-DOUBLE-CHARGE-1` (settled ? sum : placeholder for fixed
    /// categories; raw sum for discretionary; balance for the rollover bucket).
    pub spent: Money,
    /// `budgeted + spent` (signed; positive = under budget / remaining).
    pub remaining: Money,
    /// `true` for the rollover ("Other") bucket category.
    pub is_rollover: bool,
    /// `true` when this category uses the "assumed expense" (`Fixed`) placeholder.
    pub is_assumed_expense: bool,
}

// ---------------------------------------------------------------------------
// Server functions (native only; the `#[server]` macro strips the body on wasm)
// ---------------------------------------------------------------------------

/// Fetch the daily ledger for `(year, month)`, gated by session auth
/// (`BUDGET-AUTH-GATE-1`).
///
/// Returns one [`DayLedgerDto`] per day with activity (ascending), each carrying
/// its day total and the day's individual transactions grouped-ready for the
/// chorale child table. If the month record does not exist yet, returns an empty
/// ledger (`month_exists = false`) rather than an error.
///
/// Day-total semantics (`SPEC §7`): a day's `total_expense` sums only the day's
/// budget-counting (`BUDGET-STATUS-DRIVES-INCLUSION-1`), non-income, non-rollover
/// transactions. The rollover row (dated the 1st) and income rows are still
/// returned in that day's `transactions` (flagged) so the child table can show
/// them, but they do not inflate the day's expense figure. `month_total_expense`
/// is the sum of the per-day totals and therefore equals the month's expense
/// total by construction.
///
/// # Errors
///
/// `ServerFnError` (HTTP 401) when there is no valid session; HTTP 500 on any
/// persistence failure.
#[allow(clippy::unused_async, clippy::too_many_lines)]
#[server]
pub async fn get_month_ledger(
    year: i32,
    month: i32,
) -> Result<MonthLedgerDto, dioxus::prelude::ServerFnError> {
    use std::collections::HashMap;

    use budget_domain::CategoryId;

    use crate::server_state::MonthViewState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = MonthViewState::extract().await?;

    // Resolve the DB month record (may be absent if lazy-init hasn't run).
    let Some(db_month) = state
        .months
        .find_by_year_month(user.id(), year, month)
        .await
        .map_err(|e| internal_error(&e))?
    else {
        return Ok(MonthLedgerDto {
            year,
            month,
            month_exists: false,
            days: vec![],
            month_total_expense: Money::ZERO,
        });
    };

    // Category-name lookup for the child-table grouping headers. Scoped to the
    // month's budget version (the version the month references, SPEC §4.1).
    let categories = state
        .budgets
        .list_categories(db_month.budget_id)
        .await
        .map_err(|e| internal_error(&e))?;
    let name_by_id: HashMap<CategoryId, String> =
        categories.iter().map(|c| (c.id, c.name.clone())).collect();

    // Every transaction in the month (all statuses); the day-grouping core
    // applies the inclusion predicate per row for the day-total decision.
    let txns = state
        .transactions
        .list_for_month(db_month.id)
        .await
        .map_err(|e| internal_error(&e))?;

    // The buffer-financed full-price tracking rows (SPEC §4.9 D7): post for
    // TRACKING only and must NOT inflate the day/month expense totals (the budget
    // effect is the installments). Same exclusion set the close-path netting uses,
    // so the ledger totals match `counts_in_month_expense_remaining`.
    let buffer_financed = state
        .funds
        .list_buffer_financed_transaction_ids(user.id())
        .await
        .map_err(|e| internal_error(&e))?;

    let is_open = db_month.status == budget_domain::MonthStatus::Open;
    let (days, month_total) =
        build_days_with_pending(&txns, &name_by_id, &buffer_financed, is_open);

    Ok(MonthLedgerDto {
        year,
        month,
        month_exists: true,
        days,
        month_total_expense: month_total,
    })
}

/// Pure day-grouping core (`SPEC §7`): group the month's transactions by
/// calendar day (without separating a top `"Pending"` row), preserving existing
/// per-day unit-test invariants.
#[cfg(all(test, feature = "server"))]
fn build_days(
    txns: &[budget_domain::Transaction],
    name_by_id: &std::collections::HashMap<budget_domain::CategoryId, String>,
    buffer_financed_txn_ids: &[budget_domain::ids::TransactionId],
) -> (Vec<DayLedgerDto>, Money) {
    build_days_core(txns, name_by_id, buffer_financed_txn_ids, false, false)
}

/// Group the month's transactions into a top `"Pending"` row (for open unposted
/// `pending` or unmatched `expected` charges) followed by chronological closed
/// calendar days, using the single `counts_in_month_expense_remaining`
/// predicate so fund draws and buffer-financed rows never leak into totals
/// (`BUDGET-NO-DOUBLE-CHARGE-1`, `BUDGET-FUND-EARMARK-1`).
#[cfg(feature = "server")]
fn build_days_with_pending(
    txns: &[budget_domain::Transaction],
    name_by_id: &std::collections::HashMap<budget_domain::CategoryId, String>,
    buffer_financed_txn_ids: &[budget_domain::ids::TransactionId],
    is_open: bool,
) -> (Vec<DayLedgerDto>, Money) {
    build_days_core(txns, name_by_id, buffer_financed_txn_ids, true, is_open)
}

/// Shared pure day-grouping core (`SPEC §7`).
///
/// When `separate_pending` is `true`, open unposted rows (`Pending`, or
/// unmatched `Expected`) are placed in a leading `"Pending"` [`DayLedgerDto`]
/// (always emitted when `is_open` is `true`, even at `$0.00` when empty). Both
/// `"Pending"` and calendar days accumulate `total_expense` through the ONE
/// shared `counts_in_month_expense_remaining(t, &[], buffer_financed_txn_ids)
/// && !t.is_rollover` predicate so `Σ days[].total_expense == month_total`
/// always holds and fund draws / buffer-financed purchases are never leaked.
#[cfg(feature = "server")]
fn build_days_core(
    txns: &[budget_domain::Transaction],
    name_by_id: &std::collections::HashMap<budget_domain::CategoryId, String>,
    buffer_financed_txn_ids: &[budget_domain::ids::TransactionId],
    separate_pending: bool,
    is_open: bool,
) -> (Vec<DayLedgerDto>, Money) {
    use std::collections::BTreeMap;

    use budget_domain::TransactionStatus;
    use budget_domain::counts_in_month_expense_remaining;

    let mut pending_rows: Vec<LedgerTransactionDto> = Vec::new();
    let mut pending_total = Money::ZERO;
    let mut by_day: BTreeMap<chrono::NaiveDate, Vec<LedgerTransactionDto>> = BTreeMap::new();
    let mut day_total: BTreeMap<chrono::NaiveDate, Money> = BTreeMap::new();

    for t in txns {
        let is_income = t.is_income();
        let counts =
            counts_in_month_expense_remaining(t, &[], buffer_financed_txn_ids) && !t.is_rollover;
        let row_counts_in_budget = t.counts_in_budget() && !t.is_matched_placeholder();

        let status = match t.status {
            TransactionStatus::Settled => "settled",
            TransactionStatus::Expected => "expected",
            TransactionStatus::Pending => "pending",
        };

        let dto = LedgerTransactionDto {
            id: t.id.to_string(),
            date: t.date.to_string(),
            category_id: t.category_id.map(|c| c.to_string()),
            category_name: t.category_id.and_then(|c| name_by_id.get(&c).cloned()),
            uncategorized: t.category_id.is_none(),
            amount: t.amount,
            description: t.description.clone(),
            comment: t.comment.clone(),
            status: status.to_owned(),
            is_rollover: t.is_rollover,
            is_income,
            counts_in_budget: row_counts_in_budget,
            is_transfer: t.is_transfer,
        };

        let is_open_pending = separate_pending
            && (t.status == TransactionStatus::Pending
                || (t.status == TransactionStatus::Expected && !t.is_matched_placeholder()));

        if is_open_pending {
            if counts {
                pending_total += t.amount;
            }
            pending_rows.push(dto);
        } else {
            if counts {
                *day_total.entry(t.date).or_insert(Money::ZERO) += t.amount;
            }
            by_day.entry(t.date).or_default().push(dto);
        }
    }

    let mut days: Vec<DayLedgerDto> = Vec::with_capacity(by_day.len() + 1);
    let mut month_total = Money::ZERO;
    if separate_pending && (is_open || !pending_rows.is_empty()) {
        month_total += pending_total;
        days.push(DayLedgerDto {
            date: "Pending".to_owned(),
            total_expense: pending_total,
            transactions: pending_rows,
        });
    }
    for (date, transactions) in by_day {
        let total = day_total.get(&date).copied().unwrap_or(Money::ZERO);
        month_total += total;
        days.push(DayLedgerDto {
            date: date.to_string(),
            total_expense: total,
            transactions,
        });
    }

    (days, month_total)
}

/// Fetch the envelope-summary header for `(year, month)`, gated by session auth
/// (`BUDGET-AUTH-GATE-1`).
///
/// Returns per-category budgeted / spent / remaining (settled ? sum :
/// placeholder, `BUDGET-NO-DOUBLE-CHARGE-1`) plus the rolling-Other balance
/// (`SPEC §4.3`). If the month record does not exist yet, returns an empty
/// summary (`month_exists = false`).
///
/// Spent is computed from a single per-category SQL aggregate
/// (`category_spent_for_month`, `DB-NPLUSONE-1`) whose status filter is the
/// inclusion polarity of `BUDGET-STATUS-DRIVES-INCLUSION-1` (settled + expected;
/// pending and matched placeholders excluded), then run through the pure
/// `budget_domain::envelope_category_spent` predicate. Matched expected
/// placeholders are excluded by the SQL aggregate (`AND matched_transaction_id IS
/// NULL`), so a matched placeholder is never double-counted against its real
/// charge (`BUDGET-SETTLE-ON-MATCH-1`).
///
/// # Errors
///
/// `ServerFnError` (HTTP 401) when there is no valid session; HTTP 500 on any
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn get_envelope_summary(
    year: i32,
    month: i32,
) -> Result<EnvelopeSummaryDto, dioxus::prelude::ServerFnError> {
    use std::collections::HashMap;

    use budget_app_services::IncomeExpectation;
    use budget_domain::{CategoryId, MonthStatus};

    use crate::server_state::{MonthViewState, SettingsState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = MonthViewState::extract().await?;
    let expected_income = match SettingsState::try_extract().await {
        Some(settings) => {
            settings.ensure_loaded(user.id()).await;
            settings.live_income.expected_income(user.id(), year, month)
        }
        None => Money::ZERO,
    };

    let Some(db_month) = state
        .months
        .find_by_year_month(user.id(), year, month)
        .await
        .map_err(|e| internal_error(&e))?
    else {
        return Ok(EnvelopeSummaryDto {
            year,
            month,
            month_exists: false,
            is_open: false,
            categories: vec![],
            rolling_other: Money::ZERO,
            expected_income,
            budgeted_income_actual: Money::ZERO,
            new_income_actual: Money::ZERO,
            effective_income: expected_income,
            actual_spent: Money::ZERO,
            actual_remaining: expected_income,
            pending_expenses: Money::ZERO,
            month_expenses: Money::ZERO,
            income_minus_expenses: expected_income,
        });
    };

    // Independent reads run concurrently (ARCH-PARALLEL-INDEPENDENT-1).
    let (categories, spent_rows, month_txns, buffer_financed_ids) = tokio::try_join!(
        async {
            state
                .budgets
                .list_categories(db_month.budget_id)
                .await
                .map_err(|e| internal_error(&e))
        },
        async {
            state
                .transactions
                .category_spent_for_month(db_month.id)
                .await
                .map_err(|e| internal_error(&e))
        },
        async {
            state
                .transactions
                .list_for_month(db_month.id)
                .await
                .map_err(|e| internal_error(&e))
        },
        async {
            state
                .funds
                .list_buffer_financed_transaction_ids(user.id())
                .await
                .map_err(|e| internal_error(&e))
        },
    )?;

    let spent_map: HashMap<CategoryId, Money> = spent_rows
        .into_iter()
        .map(|cs| (cs.category_id, cs.spent))
        .collect();

    // Respect soft-delete `effective_until`: categories retired in a prior month
    // drop out of subsequent months unless they already carry non-zero spend in
    // this month (defensive: never hide recorded spend).
    let active_categories: Vec<budget_domain::Category> = categories
        .into_iter()
        .filter(|c| {
            c.is_active_in_month(year, month)
                || spent_map.get(&c.id).is_some_and(|s| *s != Money::ZERO)
        })
        .collect();

    let is_open = db_month.status == MonthStatus::Open;
    let (rows, rolling_other) = build_envelope_rows(&active_categories, &spent_map);
    let flow = compute_month_income_and_expenses(
        &month_txns,
        &buffer_financed_ids,
        &active_categories,
        &spent_map,
        expected_income,
        is_open,
    );

    Ok(EnvelopeSummaryDto {
        year,
        month,
        month_exists: true,
        is_open,
        categories: rows,
        rolling_other,
        expected_income,
        budgeted_income_actual: flow.budgeted_income_actual,
        new_income_actual: flow.new_income_actual,
        effective_income: flow.effective_income,
        actual_spent: flow.actual_spent,
        actual_remaining: flow.actual_remaining,
        pending_expenses: flow.pending_expenses,
        month_expenses: flow.month_expenses,
        income_minus_expenses: flow.income_minus_expenses,
    })
}

/// Pure income-vs-expense summary figures for one month (`BUDGET-MONEY-1`,
/// `SPEC §4.8`).
#[cfg(feature = "server")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MonthCashflowSummary {
    budgeted_income_actual: Money,
    new_income_actual: Money,
    effective_income: Money,
    actual_spent: Money,
    actual_remaining: Money,
    pending_expenses: Money,
    month_expenses: Money,
    income_minus_expenses: Money,
}

/// Compute exact-Decimal income, actual (closed-only) expenses, pending
/// (`expected`) expenses, committed expenses (`actual + pending + unsettled
/// assumed fixed placeholders`), and both remainders without double-counting
/// regular paychecks or settled fixed bills (`BUDGET-NO-DOUBLE-CHARGE-1`,
/// `BUDGET-MONEY-1`, `SPEC §4.5`, `§4.8`).
///
/// For an OPEN month (`is_open = true`), uses `max(expected_income, budgeted_income_actual)`
/// so mid-month cashflow does not flash red before the 2nd paycheck lands; for
/// a CLOSED month, uses `budgeted_income_actual` directly so shortfalls match
/// the committed D5 rollover net.
#[cfg(feature = "server")]
fn compute_month_income_and_expenses(
    transactions: &[budget_domain::Transaction],
    buffer_financed_ids: &[budget_domain::TransactionId],
    categories: &[budget_domain::Category],
    spent_map: &std::collections::HashMap<budget_domain::CategoryId, Money>,
    expected_income: Money,
    is_open: bool,
) -> MonthCashflowSummary {
    use budget_domain::TransactionStatus;
    use budget_domain::enums::{CategoryGrp, IncomeKind};
    use budget_domain::{
        counts_in_budget, counts_in_month_expense_remaining, envelope_category_spent,
    };

    let mut budgeted_income_actual = Money::ZERO;
    let mut new_income_actual = Money::ZERO;
    let mut actual_spent = Money::ZERO;
    let mut pending_expenses = Money::ZERO;

    for t in transactions {
        if !counts_in_budget(t.status) || t.is_matched_placeholder() || t.is_transfer {
            continue;
        }
        match t.income_kind {
            Some(IncomeKind::Budgeted) => budgeted_income_actual += t.amount,
            Some(IncomeKind::New) => new_income_actual += t.amount,
            None => {
                if counts_in_month_expense_remaining(t, &[], buffer_financed_ids) {
                    if t.status == TransactionStatus::Settled {
                        actual_spent += t.amount;
                    } else {
                        pending_expenses += t.amount;
                    }
                }
            }
        }
    }

    // Reserve unsettled assumed fixed expenses (e.g. Rent, Utilities, Phone)
    // via the single domain predicate (`BUDGET-NO-DOUBLE-CHARGE-1`). Once a
    // fixed category has any counting row in `spent_map`, its real transactions
    // above already count and the placeholder drops to zero.
    let mut assumed_fixed_placeholders = Money::ZERO;
    for cat in categories {
        if matches!(cat.grp, CategoryGrp::Fixed)
            && !cat.is_rollover_bucket
            && !spent_map.contains_key(&cat.id)
        {
            assumed_fixed_placeholders += envelope_category_spent(cat, None);
        }
    }

    let base_income = if is_open && expected_income > budgeted_income_actual {
        expected_income
    } else {
        budgeted_income_actual
    };
    let effective_income = base_income + new_income_actual;
    let actual_remaining = effective_income + actual_spent;
    let month_expenses = actual_spent + pending_expenses + assumed_fixed_placeholders;
    let income_minus_expenses = effective_income + month_expenses;

    MonthCashflowSummary {
        budgeted_income_actual,
        new_income_actual,
        effective_income,
        actual_spent,
        actual_remaining,
        pending_expenses,
        month_expenses,
        income_minus_expenses,
    }
}

/// Pure envelope-row core (`SPEC §7` / `§4.5`): turn the categories + their
/// per-category counting sums into the envelope rows + the rolling-Other balance.
///
/// Extracted from the server function so the `settled ? sum : placeholder`
/// classification and the rolling-Other resolution are unit-tested directly. Each
/// row's `spent` is `budget_domain::envelope_category_spent` (the single tested
/// predicate); `remaining = budgeted + spent`. `rolling_other` is the rollover
/// bucket category's spent (`SPEC §4.3`).
#[cfg(feature = "server")]
fn build_envelope_rows(
    categories: &[budget_domain::Category],
    spent_map: &std::collections::HashMap<budget_domain::CategoryId, Money>,
) -> (Vec<EnvelopeCategoryDto>, Money) {
    use budget_domain::envelope_category_spent;

    let mut rolling_other = Money::ZERO;
    let mut rows: Vec<EnvelopeCategoryDto> = Vec::with_capacity(categories.len());

    for cat in categories {
        // Presence in the map (not a defaulted-away Money::ZERO) is what tells
        // envelope_category_spent whether a counting row exists at all --
        // collapsing "absent" and "present but nets to zero" onto the same
        // Money::ZERO here would reintroduce the $0.00-settled-charge bug.
        let counting_sum = spent_map.get(&cat.id).copied();
        // BUDGET-NO-DOUBLE-CHARGE-1 / SPEC §4.5, in one tested domain predicate.
        let spent = envelope_category_spent(cat, counting_sum);
        let remaining = cat.amount + spent;

        if cat.is_rollover_bucket {
            rolling_other = spent;
        }

        rows.push(EnvelopeCategoryDto {
            id: cat.id.to_string(),
            name: cat.name.clone(),
            budgeted: cat.amount,
            spent,
            remaining,
            is_rollover: cat.is_rollover_bucket,
            is_assumed_expense: matches!(cat.grp, budget_domain::enums::CategoryGrp::Fixed),
        });
    }

    (rows, rolling_other)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Map a repository error to an opaque HTTP 500 `ServerFnError`.
///
/// The message carries the persistence error text for server logs; it reveals no
/// user data and no secret. Server-only (called from `#[server]` bodies, stripped
/// on wasm).
#[cfg(feature = "server")]
fn internal_error(e: &budget_domain::RepositoryError) -> dioxus::prelude::ServerFnError {
    dioxus::prelude::ServerFnError::ServerError {
        message: e.to_string(),
        code: 500,
        details: None,
    }
}

// ---------------------------------------------------------------------------
// Tests — adversarial, independent oracles (ORCH-NEW-PATH-TESTS-1)
// ---------------------------------------------------------------------------
//
// These exercise the PURE aggregation cores (`build_days`, `build_envelope_rows`)
// directly — no DB / session plumbing. The cores are exactly the logic the gated
// server functions run after their repo reads, so testing them proves the
// correctness claims the BACKEND-2 task asks for:
//   1. per-category spent matches `settled ? sum : placeholder`,
//   2. day totals sum to the month's expense total,
//   3. matched expected-expense placeholders are not double-counted
//      (BUDGET-SETTLE-ON-MATCH-1).
// Each numeric assertion is cross-checked against an INDEPENDENT oracle that
// re-derives the figure by a different route (a raw `rust_decimal` fold, or the
// naive double-count), so a copy of the production logic cannot tautologically
// green the test.
#[cfg(all(test, feature = "server"))]
mod tests {
    // Tests construct fixtures and assert on resolved values; `unwrap`/`expect` on
    // known-valid constructors is the established test pattern (see auth_gate.rs).
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::similar_names)]

    use std::collections::HashMap;

    use budget_domain::ids::{BudgetId, CategoryKey};
    use budget_domain::{
        Cadence, Category, CategoryGrp, CategoryId, IncomeKind, Money, MonthId, Transaction,
        TransactionSource, TransactionStatus, UserId,
    };
    use chrono::{NaiveDate, Utc};
    use rust_decimal::Decimal;

    use super::{
        build_days, build_days_with_pending, build_envelope_rows, compute_month_income_and_expenses,
    };

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("valid date")
    }

    /// A bare settled expense transaction on a given date / category / amount.
    fn txn(date: NaiveDate, category_id: Option<CategoryId>, amount: Money) -> Transaction {
        let now = Utc::now();
        Transaction {
            id: budget_domain::TransactionId::generate(),
            user_id: UserId::generate(),
            month_id: MonthId::generate(),
            category_id,
            account_id: None,
            date,
            amount,
            description: "t".to_owned(),
            source: TransactionSource::Manual,
            plaid_transaction_id: None,
            status: TransactionStatus::Settled,
            income_kind: None,
            is_rollover: false,
            is_fund_draw: false,
            matched_transaction_id: None,
            comment: None,
            is_transfer: false,
            plaid_category: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn category(grp: CategoryGrp, amount: Money, is_rollover_bucket: bool) -> Category {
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

    /// Independent oracle: the month's expense total computed by a flat
    /// `rust_decimal` fold over the rows the SPEC says count (settled/expected,
    /// not income, not rollover, not a matched placeholder) — a different code
    /// path from `build_days`'s grouped accumulation.
    fn oracle_month_expense(txns: &[Transaction]) -> Decimal {
        txns.iter()
            .filter(|t| {
                t.counts_in_budget()
                    && !t.is_matched_placeholder()
                    && !t.is_income()
                    && !t.is_rollover
            })
            .map(|t| t.amount.as_decimal())
            .sum()
    }

    #[test]
    fn day_totals_sum_to_the_month_expense_total() {
        // Three days of activity; assert per-day totals AND Σ days == month total,
        // cross-checked against the independent fold oracle.
        let cat = CategoryId::generate();
        let txns = vec![
            txn(day(2026, 7, 3), Some(cat), Money::from_minor(-1_000)), // -$10
            txn(day(2026, 7, 3), Some(cat), Money::from_minor(-2_550)), // -$25.50
            txn(day(2026, 7, 10), Some(cat), Money::from_minor(-4_000)), // -$40
            txn(day(2026, 7, 21), Some(cat), Money::from_minor(-999)),  // -$9.99
        ];
        let names: HashMap<CategoryId, String> = HashMap::new();

        let (days, month_total) = build_days(&txns, &names, &[]);

        // Days are ascending and one per active day.
        assert_eq!(days.len(), 3);
        assert_eq!(days[0].date, "2026-07-03");
        assert_eq!(days[1].date, "2026-07-10");
        assert_eq!(days[2].date, "2026-07-21");
        assert_eq!(days[0].total_expense, Money::from_minor(-3_550));
        assert_eq!(days[1].total_expense, Money::from_minor(-4_000));
        assert_eq!(days[2].total_expense, Money::from_minor(-999));

        // INVARIANT: Σ days[].total_expense == month_total_expense.
        let summed: Money = days.iter().map(|d| d.total_expense).sum();
        assert_eq!(summed, month_total);
        // Independent oracle (flat fold) agrees with the grouped total.
        assert_eq!(month_total.as_decimal(), oracle_month_expense(&txns));
        assert_eq!(month_total, Money::from_minor(-8_549));
    }

    #[test]
    fn pending_income_and_rollover_are_excluded_from_day_totals_but_present_in_rows() {
        let cat = CategoryId::generate();
        let mut pending = txn(day(2026, 7, 5), Some(cat), Money::from_minor(-5_000));
        pending.status = TransactionStatus::Pending; // excluded from budget math
        let mut income = txn(day(2026, 7, 5), Some(cat), Money::from_minor(300_000));
        income.income_kind = Some(IncomeKind::Budgeted); // excluded from expense total
        let mut rollover = txn(day(2026, 7, 1), Some(cat), Money::from_minor(21_200));
        rollover.is_rollover = true; // excluded from expense total
        let real = txn(day(2026, 7, 5), Some(cat), Money::from_minor(-1_234));

        let txns = vec![pending, income, rollover, real];
        let names: HashMap<CategoryId, String> = HashMap::new();
        let (days, month_total) = build_days(&txns, &names, &[]);

        // The only expense counted is the real -$12.34, on July 5.
        assert_eq!(month_total, Money::from_minor(-1_234));
        assert_eq!(month_total.as_decimal(), oracle_month_expense(&txns));

        // But every row (including pending / income / rollover) is still RETURNED
        // for the child table, flagged appropriately.
        let total_rows: usize = days.iter().map(|d| d.transactions.len()).sum();
        assert_eq!(total_rows, 4, "all rows surfaced, none hidden");
        let day5 = days
            .iter()
            .find(|d| d.date == "2026-07-05")
            .expect("july 5 present");
        assert!(
            day5.transactions
                .iter()
                .any(|t| t.status == "pending" && !t.counts_in_budget)
        );
        assert!(day5.transactions.iter().any(|t| t.is_income));
        let day1 = days
            .iter()
            .find(|d| d.date == "2026-07-01")
            .expect("july 1 present");
        assert!(day1.transactions.iter().any(|t| t.is_rollover));
        // The rollover day has rows but a ZERO expense total.
        assert_eq!(day1.total_expense, Money::ZERO);
    }

    #[test]
    fn matched_expected_placeholder_not_double_counted_with_its_real_charge() {
        // BUDGET-SETTLE-ON-MATCH-1: an expected placeholder matched to a real
        // charge drops out of the day total; only the real charge counts, so the
        // pair counts EXACTLY ONCE.
        let cat = CategoryId::generate();
        let real = txn(day(2026, 7, 9), Some(cat), Money::from_minor(-8_000));
        let mut placeholder = txn(day(2026, 7, 9), Some(cat), Money::from_minor(-8_000));
        placeholder.status = TransactionStatus::Expected;
        placeholder.matched_transaction_id = Some(real.id);
        assert!(placeholder.is_matched_placeholder());

        let txns = vec![real, placeholder];
        let names: HashMap<CategoryId, String> = HashMap::new();
        let (_days, month_total) = build_days(&txns, &names, &[]);

        // Counts once (-$80), NOT twice (-$160 would be the double-count bug).
        assert_eq!(month_total, Money::from_minor(-8_000));
        assert_ne!(month_total, Money::from_minor(-16_000));
        assert_eq!(month_total.as_decimal(), oracle_month_expense(&txns));
    }

    #[test]
    fn fund_draw_and_buffer_financed_rows_are_excluded_from_day_totals() {
        // BUDGET-NO-DOUBLE-CHARGE-1 / SPEC §4.9 D7: after triage, a PayFromSavings
        // row carries is_fund_draw=true (money already expensed at contribution
        // time) and a SpreadOverMonths full-price tracking row is referenced by a
        // repayment obligation. NEITHER may inflate the day/month expense total —
        // only the ordinary expense counts. This mirrors the month-close net so the
        // ledger and the rollover math agree.
        let cat = CategoryId::generate();

        // An ordinary in-month expense (PayDirectly) — counts: -$30.
        let direct = txn(day(2026, 7, 8), Some(cat), Money::from_minor(-3_000));

        // A fund-draw (PayFromSavings) — categorized + settled but is_fund_draw — must
        // NOT count.
        let mut fund_draw = txn(day(2026, 7, 8), Some(cat), Money::from_minor(-5_000));
        fund_draw.is_fund_draw = true;

        // A buffer-financed full-price tracking row (SpreadOverMonths) — uncategorized,
        // is_fund_draw=false, but referenced by an obligation — must NOT count.
        let buffer_financed = txn(day(2026, 7, 8), None, Money::from_minor(-200_000));
        let buffer_ids = vec![buffer_financed.id];

        let txns = vec![direct, fund_draw, buffer_financed];
        let names: HashMap<CategoryId, String> = HashMap::new();
        let (days, month_total) = build_days(&txns, &names, &buffer_ids);

        // Only the -$30 ordinary expense counts; the draw (-$50) and the
        // full-price (-$2000) are excluded.
        assert_eq!(month_total, Money::from_minor(-3_000));
        // Independent fold over the SAME D6/D7 rules, different code path.
        let oracle: Decimal = txns
            .iter()
            .filter(|t| {
                t.counts_in_budget()
                    && !t.is_matched_placeholder()
                    && !t.is_income()
                    && !t.is_rollover
                    && !t.is_fund_draw
                    && !buffer_ids.contains(&t.id)
            })
            .map(|t| t.amount.as_decimal())
            .sum();
        assert_eq!(month_total.as_decimal(), oracle);

        // The naive double-count bug (summing everything) would be -$2080 — assert
        // we are NOT that.
        assert_ne!(month_total, Money::from_minor(-208_000));

        // All three rows are still surfaced in the child table (read-only display).
        let total_rows: usize = days.iter().map(|d| d.transactions.len()).sum();
        assert_eq!(total_rows, 3, "every row surfaced, none hidden");
    }

    #[test]
    fn category_names_populate_child_rows_and_uncategorized_is_flagged() {
        let cat = CategoryId::generate();
        let mut names = HashMap::new();
        names.insert(cat, "Groceries".to_owned());

        let categorized = txn(day(2026, 7, 2), Some(cat), Money::from_minor(-2_000));
        let uncategorized = txn(day(2026, 7, 2), None, Money::from_minor(-1_000));
        let (days, _) = build_days(&[categorized, uncategorized], &names, &[]);

        let rows = &days[0].transactions;
        let g = rows
            .iter()
            .find(|r| r.category_name.as_deref() == Some("Groceries"))
            .expect("named row present");
        assert!(!g.uncategorized);
        let u = rows
            .iter()
            .find(|r| r.uncategorized)
            .expect("uncategorized row");
        assert!(u.category_id.is_none());
        assert!(u.category_name.is_none());
    }

    #[test]
    fn transfer_flag_propagates_to_child_rows_and_is_excluded_from_day_total() {
        // BUDGET-TRANSFER-EXCLUDE-1 / SPEC §4.11 D10: a transfer row (both legs)
        // must appear in the child-table rows (tracked) but must NOT inflate the
        // day-total (excluded from budget math, already enforced by the server-side
        // predicate via counts_in_month_expense_remaining). This test proves the
        // ledger's build_days propagates is_transfer correctly to the DTO flag AND
        // that the transfer amount is absent from the day total — matching what the
        // monthly-close net computation does (the same predicate).
        let cat = CategoryId::generate();

        // An ordinary in-month expense: -$50.
        let direct = txn(day(2026, 7, 15), Some(cat), Money::from_minor(-5_000));

        // The checking-outflow leg of a credit-card payment (transfer): -$400.
        // is_transfer = true → excluded from day total AND month total.
        let mut transfer_out = txn(day(2026, 7, 15), None, Money::from_minor(-40_000));
        transfer_out.is_transfer = true;

        // The card-side credit leg (transfer): +$400.
        // Also is_transfer = true → excluded from day total (not an income offset).
        let mut transfer_in = txn(day(2026, 7, 15), None, Money::from_minor(40_000));
        transfer_in.is_transfer = true;

        let names: HashMap<CategoryId, String> = HashMap::new();
        let (days, month_total) = build_days(&[direct, transfer_out, transfer_in], &names, &[]);

        // Only the -$50 ordinary expense counts toward the day and month total;
        // the two transfer legs cancel in reality but are EACH excluded, not summed.
        assert_eq!(month_total, Money::from_minor(-5_000));
        assert_ne!(
            month_total,
            Money::from_minor(-45_000),
            "transfer outflow must NOT inflate the day total"
        );

        // All three rows are surfaced in the child table (tracked, not hidden).
        let rows = &days[0].transactions;
        assert_eq!(
            rows.len(),
            3,
            "all rows present — transfers tracked in ledger"
        );

        // The transfer rows carry is_transfer = true on the DTO, so the ledger UI
        // can render the Transfer badge (independent oracle: flag matches what was set).
        let transfer_rows: Vec<_> = rows.iter().filter(|r| r.is_transfer).collect();
        assert_eq!(transfer_rows.len(), 2, "both transfer legs flagged");

        // The ordinary expense row is NOT flagged as a transfer.
        let non_transfer: Vec<_> = rows.iter().filter(|r| !r.is_transfer).collect();
        assert_eq!(non_transfer.len(), 1);
    }

    // -- envelope -----------------------------------------------------------

    /// Independent oracle for a fixed category's spent: re-implements
    /// `settled ? sum : placeholder` inline (no call to the production
    /// predicate), so the test cannot be tautological.
    fn oracle_fixed_spent(amount: Money, counting_sum: Money) -> Money {
        if counting_sum == Money::ZERO {
            Money::from_decimal(-amount.as_decimal()) // placeholder
        } else {
            counting_sum // settled -> the real sum, NOT placeholder + sum
        }
    }

    #[test]
    fn envelope_spent_matches_settled_sum_or_placeholder_predicate() {
        // Two fixed categories: one unsettled (no txns -> placeholder), one
        // settled (a real charge -> the real sum); one discretionary (raw sum).
        let rent = category(CategoryGrp::Fixed, Money::from_minor(200_000), false); // $2000
        let utilities = category(CategoryGrp::Fixed, Money::from_minor(15_000), false); // $150
        let groceries = category(CategoryGrp::Discretionary, Money::from_minor(50_000), false);

        let mut spent_map: HashMap<CategoryId, Money> = HashMap::new();
        // rent unsettled (absent from the map).
        spent_map.insert(utilities.id, Money::from_minor(-14_500)); // settled $145
        spent_map.insert(groceries.id, Money::from_minor(-31_277)); // $312.77

        let cats = vec![rent.clone(), utilities.clone(), groceries.clone()];
        let (rows, rolling) = build_envelope_rows(&cats, &spent_map);

        assert_eq!(rolling, Money::ZERO, "no rollover bucket present");

        let rent_row = &rows[0];
        // Unsettled fixed -> placeholder (-$2000), provably not the (absent) sum.
        assert_eq!(rent_row.spent, oracle_fixed_spent(rent.amount, Money::ZERO));
        assert_eq!(rent_row.spent, Money::from_minor(-200_000));
        // remaining = budgeted + spent = 2000 + (-2000) = 0.
        assert_eq!(rent_row.remaining, Money::ZERO);

        let util_row = &rows[1];
        // Settled fixed -> the real sum (-$145), NOT placeholder + sum.
        assert_eq!(
            util_row.spent,
            oracle_fixed_spent(utilities.amount, Money::from_minor(-14_500))
        );
        assert_eq!(util_row.spent, Money::from_minor(-14_500));
        assert_ne!(
            util_row.spent,
            Money::from_minor(-15_000) + Money::from_minor(-14_500),
            "must NOT be placeholder + sum (the double-charge bug)"
        );
        // remaining = 150 + (-145) = +$5 under budget.
        assert_eq!(util_row.remaining, Money::from_minor(500));

        let groc_row = &rows[2];
        // Discretionary -> raw sum.
        assert_eq!(groc_row.spent, Money::from_minor(-31_277));
    }

    #[test]
    fn rolling_other_is_the_rollover_bucket_balance() {
        let other = category(CategoryGrp::Discretionary, Money::ZERO, true);
        let groceries = category(CategoryGrp::Discretionary, Money::from_minor(50_000), false);

        let mut spent_map: HashMap<CategoryId, Money> = HashMap::new();
        spent_map.insert(other.id, Money::from_minor(21_200)); // +$212 carryover
        spent_map.insert(groceries.id, Money::from_minor(-30_000));

        let (rows, rolling) = build_envelope_rows(&[other.clone(), groceries], &spent_map);
        // rolling_other == the rollover bucket category's spent, verbatim.
        assert_eq!(rolling, Money::from_minor(21_200));
        let other_row = rows.iter().find(|r| r.is_rollover).expect("rollover row");
        assert_eq!(other_row.spent, Money::from_minor(21_200));
    }

    #[test]
    fn month_income_and_expenses_never_double_counts_paychecks() {
        use budget_domain::enums::IncomeKind;

        let expected = Money::from_minor(600_000); // $6,000 budgeted (2 x $3,000)
        let cat = CategoryId::generate();

        let mut pay1 = txn(day(2026, 12, 1), None, Money::from_minor(300_000));
        pay1.income_kind = Some(IncomeKind::Budgeted);
        let mut pay2 = txn(day(2026, 12, 15), None, Money::from_minor(300_000));
        pay2.income_kind = Some(IncomeKind::Budgeted);
        let mut cashback = txn(day(2026, 12, 10), None, Money::from_minor(5_000));
        cashback.income_kind = Some(IncomeKind::New);
        let rent = txn(day(2026, 12, 1), Some(cat), Money::from_minor(-300_000));
        let mut transfer = txn(day(2026, 12, 5), None, Money::from_minor(-120_000));
        transfer.is_transfer = true;

        // Mid-month (open, 1 paycheck received): effective income = $6,000 + $50 cashback = $6,050.
        let empty_spent = HashMap::new();
        let mid = compute_month_income_and_expenses(
            &[
                pay1.clone(),
                cashback.clone(),
                rent.clone(),
                transfer.clone(),
            ],
            &[],
            &[],
            &empty_spent,
            expected,
            true,
        );
        assert_eq!(mid.effective_income, Money::from_minor(605_000));
        assert_eq!(mid.month_expenses, Money::from_minor(-300_000));
        assert_eq!(mid.income_minus_expenses, Money::from_minor(305_000));

        // Closed month with shortfall (only 1 paycheck received): uses actual ($3,050), not expected.
        let closed_short = compute_month_income_and_expenses(
            &[pay1.clone(), cashback.clone(), rent.clone()],
            &[],
            &[],
            &empty_spent,
            expected,
            false,
        );
        assert_eq!(closed_short.effective_income, Money::from_minor(305_000));
        assert_eq!(closed_short.income_minus_expenses, Money::from_minor(5_000));

        // End of month (both paychecks received): STILL $6,050 (never $12,050!).
        let full = compute_month_income_and_expenses(
            &[pay1, pay2, cashback, rent, transfer],
            &[],
            &[],
            &empty_spent,
            expected,
            true,
        );
        assert_eq!(full.budgeted_income_actual, Money::from_minor(600_000));
        assert_eq!(full.effective_income, Money::from_minor(605_000));
        assert_eq!(full.income_minus_expenses, Money::from_minor(305_000));
    }

    #[test]
    fn month_income_and_expenses_includes_unsettled_fixed_and_rollover_without_double_charging() {
        // Regression test (PROC-REGRESSION-TEST-1, BUDGET-NO-DOUBLE-CHARGE-1):
        // Expected income = $5,836.03, unsettled fixed categories total $2,834.82,
        // rollover carried into Other = -$1,762.92.
        // Total expenses (spent + assumed + rollover) = -$4,597.74.
        // Total remainder (Income - Expenses) = $5,836.03 - $4,597.74 = $1,238.29.
        let expected = Money::from_minor(583_603);
        let rent_cat = category(CategoryGrp::Fixed, Money::from_minor(240_000), false);
        let util_cat = category(CategoryGrp::Fixed, Money::from_minor(20_000), false);
        let other_fixed = category(CategoryGrp::Fixed, Money::from_minor(23_482), false);
        let groceries_cat = category(CategoryGrp::Discretionary, Money::from_minor(50_000), false);
        let other_cat = category(CategoryGrp::Discretionary, Money::from_minor(140_121), true);

        let mut rollover = txn(
            day(2026, 12, 1),
            Some(other_cat.id),
            Money::from_minor(-176_292),
        );
        rollover.is_rollover = true;

        let cats = vec![
            rent_cat.clone(),
            util_cat.clone(),
            other_fixed.clone(),
            groceries_cat.clone(),
            other_cat.clone(),
        ];

        let mut spent_map = HashMap::new();
        spent_map.insert(other_cat.id, Money::from_minor(-176_292));

        let open_start = compute_month_income_and_expenses(
            std::slice::from_ref(&rollover),
            &[],
            &cats,
            &spent_map,
            expected,
            true,
        );
        assert_eq!(open_start.effective_income, Money::from_minor(583_603));
        assert_eq!(open_start.month_expenses, Money::from_minor(-459_774));
        assert_eq!(open_start.income_minus_expenses, Money::from_minor(123_829));

        // Once Utilities settles at -$122.64 (under its $200 placeholder), the real
        // charge REPLACES the placeholder (+$77.36 net improvement, never double-charged).
        let util_actual = txn(
            day(2026, 12, 5),
            Some(util_cat.id),
            Money::from_minor(-12_264),
        );
        spent_map.insert(util_cat.id, Money::from_minor(-12_264));

        let after_util = compute_month_income_and_expenses(
            &[rollover.clone(), util_actual.clone()],
            &[],
            &cats,
            &spent_map,
            expected,
            true,
        );
        assert_eq!(after_util.actual_spent, Money::from_minor(-188_556));
        assert_eq!(after_util.actual_remaining, Money::from_minor(395_047));
        assert_eq!(after_util.pending_expenses, Money::ZERO);
        assert_eq!(after_util.month_expenses, Money::from_minor(-452_038));
        assert_eq!(after_util.income_minus_expenses, Money::from_minor(131_565));

        // Adding a pending (expected) $48.20 Amazon order reduces Committed
        // Remainder immediately while leaving Actual (Closed Only) unchanged.
        let mut amazon_pending = txn(
            day(2026, 12, 6),
            Some(groceries_cat.id),
            Money::from_minor(-4_820),
        );
        amazon_pending.status = TransactionStatus::Expected;
        spent_map.insert(groceries_cat.id, Money::from_minor(-4_820));

        let with_pending = compute_month_income_and_expenses(
            &[rollover, util_actual, amazon_pending],
            &[],
            &cats,
            &spent_map,
            expected,
            true,
        );
        assert_eq!(with_pending.actual_spent, Money::from_minor(-188_556));
        assert_eq!(with_pending.actual_remaining, Money::from_minor(395_047));
        assert_eq!(with_pending.pending_expenses, Money::from_minor(-4_820));
        assert_eq!(with_pending.month_expenses, Money::from_minor(-456_858));
        assert_eq!(
            with_pending.income_minus_expenses,
            Money::from_minor(126_745)
        );
    }

    #[test]
    fn build_days_with_pending_surfaces_open_expected_and_excludes_fund_draw_and_buffer_financed() {
        let cat = CategoryId::generate();
        let closed = txn(day(2026, 12, 2), Some(cat), Money::from_minor(-3_500));
        let mut pending_amazon = txn(day(2026, 12, 6), Some(cat), Money::from_minor(-4_820));
        pending_amazon.status = TransactionStatus::Expected;
        let mut matched_old = txn(day(2026, 12, 2), Some(cat), Money::from_minor(-3_500));
        matched_old.status = TransactionStatus::Expected;
        matched_old.matched_transaction_id = Some(closed.id);

        // Expected fund-draw & buffer-financed rows appear in Pending for tracking
        // but MUST NOT leak into Pending total or distort closed-day totals
        // (BUDGET-FUND-EARMARK-1, BUDGET-NO-DOUBLE-CHARGE-1).
        let mut expected_fund_draw = txn(day(2026, 12, 2), Some(cat), Money::from_minor(-7_500));
        expected_fund_draw.status = TransactionStatus::Expected;
        expected_fund_draw.is_fund_draw = true;

        let mut expected_buffer = txn(day(2026, 12, 2), None, Money::from_minor(-90_000));
        expected_buffer.status = TransactionStatus::Expected;
        let buffer_ids = vec![expected_buffer.id];

        let names: HashMap<CategoryId, String> = HashMap::new();
        let (days, month_total) = build_days_with_pending(
            &[
                closed,
                pending_amazon,
                matched_old,
                expected_fund_draw,
                expected_buffer,
            ],
            &names,
            &buffer_ids,
            true,
        );

        assert_eq!(days.len(), 2, "Pending row + 2026-12-02 closed day only");
        assert_eq!(days[0].date, "Pending");
        assert_eq!(
            days[0].total_expense,
            Money::from_minor(-4_820),
            "only the ordinary expected Amazon order counts in Pending total"
        );
        assert_eq!(days[0].transactions.len(), 3);
        assert_eq!(days[1].date, "2026-12-02");
        assert_eq!(
            days[1].total_expense,
            Money::from_minor(-3_500),
            "closed day total unaffected by excluded expected rows"
        );

        let summed: Money = days.iter().map(|d| d.total_expense).sum();
        assert_eq!(summed, month_total);
        assert_eq!(month_total, Money::from_minor(-8_320));

        // Open month with zero pending rows still surfaces Pending ($0.00) at top.
        let (empty_open, empty_total) = build_days_with_pending(&[], &names, &[], true);
        assert_eq!(empty_open.len(), 1);
        assert_eq!(empty_open[0].date, "Pending");
        assert_eq!(empty_open[0].total_expense, Money::ZERO);
        assert_eq!(empty_total, Money::ZERO);
    }
}
