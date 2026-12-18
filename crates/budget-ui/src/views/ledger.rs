//! The MONTH LEDGER screen (`SPEC §7`) — FRONTEND-1.
//!
//! The main authenticated view. Replaces the retired B4 read-only category-row
//! month view. Structure (`SPEC §7`, DECIDED 2026-06-09):
//!
//!   - **Month selector** (prev / current / next) at the top.
//!   - A **collapsible envelope-summary header** (`get_envelope_summary`): each
//!     category's budgeted / spent / remaining + the rolling-Other balance
//!     (`SPEC §4.3`), currency-formatted from the `rust_decimal`-backed DTO.
//!   - A **chorale parent `Table` with ONE ROW PER DAY** (`get_month_ledger`):
//!     date + the day's total expense. `detail_renderer` (a chorale `Callback`
//!     per the integration cheat-sheet) expands a day into a child `Table`
//!     (`inline: true`) of that day's transactions, **grouped by category**
//!     (`s.grouping = [ColumnId("category")]`) with `AggregatorKind::Sum` on the
//!     amount column (the per-category daily subtotal).
//!   - **Inline editing** on the child transaction rows, three fields
//!     (`SPEC §7`): `category` (an `EditorKind::Select` dropdown over the user's
//!     category names), `comment` (`EditorKind::Text`) and the name
//!     (`EditorKind::Text`, the owner's local name, m0021; the bank's text stays
//!     in its own read-only "Bank text" column). Everything else (amount, date)
//!     omits `.editor()` and stays read-only.
//!     `on_commit_edit` resolves the edited field by `edit.column_id` and calls
//!     the `update_transaction_inline` BACKEND-4 server function.
//!
//! ## Money representation (`BUDGET-MONEY-1`)
//!
//! Every monetary field on the DTOs is [`budget_domain::Money`] (Decimal-backed,
//! exact). The ONLY float in this module is the `Decimal -> f64` conversion at
//! the chorale `CellValue::Float` accessor boundary (for display + chorale's
//! `Sum` aggregation); the `Money`/`Decimal` value is the source of truth and is
//! never mutated through the float. Currency formatting for the envelope header
//! is done from the exact `Decimal` (`fmt_currency`), not from an f64.
//!
//! ## chorale API (cited to `docs/planning/chorale-integration-cheatsheet.md`)
//!
//! - master/detail: `detail_renderer: Callback<DayRow, Element>` (cheat-sheet §1,
//!   `Callback` NOT `EventHandler`); child `Table { inline: true }` (§1).
//! - grouping + aggregation: `s.grouping = vec![ColumnId("category")]` (§2) +
//!   `.aggregator(AggregatorKind::Sum)` on the amount column (§2).
//! - in-cell editing: `category` -> `.editor(EditorKind::Select { options })`,
//!   `comment` -> `.editor(EditorKind::Text)`; one `on_commit_edit:
//!   EventHandler<CommittedEdit<TxnRow>>` matching on `edit.column_id` +
//!   `handle.update_row` (§3).

use std::collections::HashMap;

use chorale_core::{
    AggregatorKind, Alignment, CellValue, ColumnDef, ColumnId, CommittedEdit, CurrencyCode,
    EditorKind, PaginationMode, RenderKind, RowId, TableState, set_pagination_mode,
};
use chorale_dioxus::{Table, UseTableHandle, use_table};
use dioxus::prelude::*;
use rust_decimal::prelude::ToPrimitive;

use crate::Route;
use crate::components::{KeyColumnsToggle, NavBar, WindowControls, use_key_columns};
use crate::services::{
    DayLedgerDto, EnvelopeCategoryDto, EnvelopeSummaryDto, InlineEditRequest, LedgerTransactionDto,
    MonthLedgerDto, delete_ledger_transaction, ensure_month, get_data_source_modes,
    get_envelope_summary, get_month_ledger, logout, set_transaction_transfer, undo_split_or_hold,
    update_transaction_inline,
};
use crate::views::BudgetAssistantPanel;

// ---------------------------------------------------------------------------
// Row types for the chorale tables
// ---------------------------------------------------------------------------

/// One PARENT row: a single day in the month ledger (`SPEC §7`).
///
/// `total_expense` is the day's signed expense total as an `f64` ONLY for the
/// chorale currency cell; the exact `Money` lives server-side and is not
/// recomputed here. `date_iso` (`YYYY-MM-DD`) drives the date cell.
#[derive(Clone, PartialEq)]
struct DayRow {
    /// Display label in the Date column (`"Pending"` or ISO `"YYYY-MM-DD"`).
    date_label: String,
    /// The day's transactions, carried so the detail renderer can build the
    /// child table without an extra fetch (the ledger fetch already returned
    /// them).
    transactions: Vec<LedgerTransactionDto>,
    /// Day income total as f64 — chorale `CellValue::Float` boundary only.
    total_income_f64: f64,
    /// Day expense total as f64 — chorale `CellValue::Float` boundary only.
    total_expense_f64: f64,
    /// Day net total (`income + expenses`) as f64 — chorale boundary only.
    day_net_f64: f64,
    /// Cumulative month-to-date running total as f64 — chorale boundary only.
    running_total_f64: f64,
}

/// One CHILD row: a single transaction in a day's drill-down (`SPEC §7`).
///
/// `category` + `comment` are the two editable fields. `txn_id` is the stable
/// server id used by the inline-edit server function; it is NOT a chorale column
/// (read-only display columns + the two editors are the only visible cells).
// The bool flags are independent facts, not a state machine, so separate fields are clearest.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, PartialEq)]
struct TxnRow {
    /// Server transaction id (the inline-edit target). Not displayed.
    txn_id: String,
    date: chrono::NaiveDate,
    /// The name shown and edited: the owner's local name, or the bank's text
    /// when not renamed.
    description: String,
    /// The bank's own text (read-only; matching keys off it).
    bank_description: String,
    /// Current category NAME (the `Select` editor's value is a name); empty
    /// string when uncategorized.
    category: String,
    comment: String,
    /// Amount as f64 — chorale `CellValue::Float` boundary only.
    amount_f64: f64,
    /// `true` for an internal account movement (credit-card payment,
    /// checking-to-savings transfer) — `BUDGET-TRANSFER-EXCLUDE-1`.
    is_transfer: bool,
    /// Held money (§2.11): never income or an expense.
    is_held: bool,
    /// A split payment's bank row or one of its parts (§2.11).
    is_split: bool,
    /// Adds to the day total (server-computed); the group Σ sums only these.
    counts_in_day_total: bool,
    /// Lowercase settlement status (`"settled"` / `"expected"` / `"pending"`).
    status: String,
}

// ---------------------------------------------------------------------------
// Decimal -> f64 at the chorale accessor boundary (BUDGET-MONEY-1)
// ---------------------------------------------------------------------------

/// Convert a `Money` to `f64` for a chorale `CellValue::Float`.
///
/// This is the SINGLE sanctioned `Decimal -> f64` site (`BUDGET-MONEY-1`): the
/// f64 exists only so chorale can render the currency cell and `Sum`-aggregate a
/// category subtotal. The exact `Money`/`Decimal` remains the source of truth on
/// the server; nothing in the budget math is ever read back from this f64.
fn money_to_cell_f64(m: budget_domain::Money) -> f64 {
    m.as_decimal().to_f64().unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// Currency formatting for the envelope header (from exact Decimal, no float)
// ---------------------------------------------------------------------------

/// Format a `Money` as a US-currency string (e.g. `$1,234.56`, `-$42.00`).
///
/// Operates on the exact `Decimal` (round to cents, then group the integer part)
/// — NO float is involved, so this is `BUDGET-MONEY-1`-clean even though it is a
/// display helper. Negative values render with a leading `-` before the `$`.
pub(crate) fn fmt_currency(m: budget_domain::Money) -> String {
    let d = m.as_decimal().round_dp(2);
    let negative = d.is_sign_negative() && !d.is_zero();
    let abs = d.abs();
    // Decimal Display gives a fixed-point string; split into integer/fraction.
    let s = format!("{abs:.2}");
    let (int_part, frac_part) = s.split_once('.').unwrap_or((s.as_str(), "00"));

    // Group the integer part with thousands separators.
    let bytes = int_part.as_bytes();
    let mut grouped = String::with_capacity(int_part.len() + int_part.len() / 3);
    let len = bytes.len();
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(*b as char);
    }

    if negative {
        format!("-${grouped}.{frac_part}")
    } else {
        format!("${grouped}.{frac_part}")
    }
}

// ---------------------------------------------------------------------------
// Parent (day) columns
// ---------------------------------------------------------------------------

fn day_columns() -> Vec<ColumnDef<DayRow>> {
    vec![
        ColumnDef::new(ColumnId("date"), "Date", |d: &DayRow| {
            CellValue::Text(d.date_label.clone())
        })
        .sortable()
        .initial_width(150.0),
        ColumnDef::new(ColumnId("income"), "Income", |d: &DayRow| {
            CellValue::Float(d.total_income_f64)
        })
        .alignment(Alignment::Right)
        .render_kind(RenderKind::Currency(CurrencyCode::USD))
        .sortable()
        .initial_width(130.0),
        ColumnDef::new(ColumnId("expenses"), "Expenses", |d: &DayRow| {
            CellValue::Float(d.total_expense_f64)
        })
        .alignment(Alignment::Right)
        .render_kind(RenderKind::Currency(CurrencyCode::USD))
        .sortable()
        .initial_width(130.0),
        ColumnDef::new(ColumnId("total"), "Day total", |d: &DayRow| {
            CellValue::Float(d.day_net_f64)
        })
        .alignment(Alignment::Right)
        .render_kind(RenderKind::Currency(CurrencyCode::USD))
        .sortable()
        .initial_width(130.0),
        ColumnDef::new(ColumnId("running"), "Running total", |d: &DayRow| {
            CellValue::Float(d.running_total_f64)
        })
        .alignment(Alignment::Right)
        .render_kind(RenderKind::Currency(CurrencyCode::USD))
        .sortable()
        .initial_width(140.0),
    ]
}

// ---------------------------------------------------------------------------
// Child (transaction) columns — category + comment editable, rest read-only
// ---------------------------------------------------------------------------

/// Build the child transaction columns. `category_options` is the set of
/// category NAMES the `Select` editor offers (cheat-sheet §3).
fn txn_columns(category_options: Vec<String>) -> Vec<ColumnDef<TxnRow>> {
    vec![
        // READ-ONLY: date.
        ColumnDef::new(ColumnId("date"), "Date", |t: &TxnRow| {
            CellValue::Date(t.date)
        })
        .render_kind(RenderKind::Date)
        .initial_width(120.0),
        // EDITABLE: the name. Shows the owner's local name (m0021) or, when not
        // renamed, the bank's text. Editing sets only the local name; clearing
        // the cell shows the bank's text again.
        ColumnDef::new(ColumnId("description"), "Name", |t: &TxnRow| {
            CellValue::Text(t.description.clone())
        })
        .editor(EditorKind::Text)
        .initial_width(240.0),
        // READ-ONLY: the bank's own text, what matching keys off.
        ColumnDef::new(ColumnId("bank"), "Bank text", |t: &TxnRow| {
            CellValue::Text(t.bank_description.clone())
        })
        .initial_width(220.0),
        // READ-ONLY: transfer badge (BUDGET-TRANSFER-EXCLUDE-1 / SPEC §4.11 D10).
        // Renders "Transfer" for internal account movements (credit-card payments,
        // checking-to-savings) and blank for ordinary rows so the column is not
        // visually noisy. No editor — this is a server-controlled flag. The day-total
        // exclusion is already enforced server-side; this column makes it visible to
        // Zach so a transfer reads as tracked-but-not-counted, not silently absent.
        // TODO(visual-polish): switch to a CSS-badged cell once chorale supports a
        // custom cell renderer. For now, the text label + `txn-row--transfer` row
        // class (applied via DayDetail wrapper) conveys the distinction.
        ColumnDef::new(ColumnId("type"), "Type", |t: &TxnRow| {
            if t.is_held {
                CellValue::Text("Held".to_owned())
            } else if t.is_split && t.is_transfer {
                CellValue::Text("Split".to_owned())
            } else if t.is_split {
                CellValue::Text("Split part".to_owned())
            } else if t.is_transfer {
                CellValue::Text("Transfer".to_owned())
            } else if t.status == "expected" || t.status == "pending" {
                CellValue::Text("Pending".to_owned())
            } else {
                CellValue::Text(String::new())
            }
        })
        .initial_width(90.0),
        // EDITABLE: category — native dropdown over the user's category names
        // (cheat-sheet §3, EditorKind::Select). Grouped on; carries no aggregator
        // (it is the group key).
        ColumnDef::new(ColumnId("category"), "Category", |t: &TxnRow| {
            CellValue::Text(t.category.clone())
        })
        .editor(EditorKind::Select {
            options: category_options,
        })
        .initial_width(160.0),
        // EDITABLE: free-text comment (cheat-sheet §3, EditorKind::Text).
        ColumnDef::new(ColumnId("comment"), "Comment", |t: &TxnRow| {
            CellValue::Text(t.comment.clone())
        })
        .editor(EditorKind::Text)
        .initial_width(220.0),
        // READ-ONLY + AGGREGATED: amount. No .editor() => read-only. The group
        // header's Σ adds only the rows that count toward the day total (see
        // `counted_sum`), so the groups add up to the day total.
        ColumnDef::new(ColumnId("amount"), "Amount", |t: &TxnRow| {
            CellValue::Float(t.amount_f64)
        })
        .alignment(Alignment::Right)
        .render_kind(RenderKind::Currency(CurrencyCode::USD))
        .aggregator(AggregatorKind::Custom(std::sync::Arc::new(counted_sum)))
        .initial_width(140.0),
    ]
}

/// The group header's Σ: the sum of the rows that add to the day total. A plain
/// Sum also added excluded rows; a split day showed $3,987.42 (payment, parts,
/// held deposit and its return) while its day total was $0.00. The f64 sum is a
/// display value only (`BUDGET-MONEY-1`): the money math is server-side.
///
/// Rust's f64 sum of no values is -0.0, which rendered as "$-0.00" on a group
/// of only transfers; adding 0.0 turns -0.0 into 0.0 and changes nothing else.
fn counted_sum(rows: &[&TxnRow]) -> CellValue {
    let total: f64 = rows
        .iter()
        .filter(|r| r.counts_in_day_total)
        .map(|r| r.amount_f64)
        .sum();
    CellValue::Float(total + 0.0)
}

// ---------------------------------------------------------------------------
// Navigation helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Key columns (phone width): the day grid keeps Description, Category, Amount
// ---------------------------------------------------------------------------

/// Transaction columns that collapse at phone width while "Key columns" is on.
/// The day is already the parent row's label, Type is a hint, and Comment is
/// still editable with the setting off.
const LEDGER_OPTIONAL_COLUMNS: [&str; 4] = ["date", "bank", "type", "comment"];

/// Phone-width widths (px) for the columns that stay, sized so the three fit a
/// 375 px iPhone inside the day row's frame.
const LEDGER_KEY_COLUMN_WIDTHS: [(&str, f64); 3] = [
    ("description", 136.0),
    ("category", 118.0),
    ("amount", 88.0),
];

/// The transaction table's state with the key-columns setting applied
/// (`active`) or lifted. `None` when nothing would change, so the caller skips
/// a redundant signal write (and re-render) on every desktop mount.
fn apply_ledger_key_columns(
    state: &TableState<TxnRow>,
    active: bool,
) -> Option<TableState<TxnRow>> {
    let already = LEDGER_OPTIONAL_COLUMNS
        .iter()
        .all(|id| state.is_column_visible(ColumnId(id)) != active)
        && LEDGER_KEY_COLUMN_WIDTHS.iter().all(|(id, w)| {
            let set = state.column_widths.get(&ColumnId(id)).copied();
            if active {
                set == Some(*w)
            } else {
                set.is_none()
            }
        });
    if already {
        return None;
    }
    let mut next = state.clone();
    for id in LEDGER_OPTIONAL_COLUMNS {
        next = chorale_core::set_column_visibility(&next, ColumnId(id), !active);
    }
    for (id, width) in LEDGER_KEY_COLUMN_WIDTHS {
        next = if active {
            match chorale_core::set_column_width(&next, ColumnId(id), width) {
                Ok(s) => s,
                Err(_) => next,
            }
        } else {
            chorale_core::reset_column_width(&next, ColumnId(id))
        };
    }
    Some(next)
}

fn prev_month(year: i32, month: i32) -> (i32, i32) {
    if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    }
}

fn next_month(year: i32, month: i32) -> (i32, i32) {
    if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    }
}

/// Current year + month, for initialising the nav signal on mount. Display-only
/// (no money math), so not a `BUDGET-MONEY-1` concern.
fn current_ym() -> (i32, i32) {
    use chrono::{Datelike, Utc};
    let now = Utc::now();
    let month = i32::try_from(now.month()).unwrap_or(1);
    (now.year(), month)
}

/// Month label ("July 2026").
fn month_label(year: i32, month: i32) -> String {
    let name = match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "Unknown",
    };
    format!("{name} {year}")
}

/// Parse an ISO `YYYY-MM-DD` date for a chorale `CellValue::Date`. A malformed
/// value (should never happen — the server emits ISO) falls back to the epoch so
/// the row still renders rather than panicking.
fn parse_iso_date(s: &str) -> chrono::NaiveDate {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .unwrap_or_else(|_| chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Row builders
// ---------------------------------------------------------------------------

/// Build the parent day rows from the month-ledger DTO. `RowId`s are generated
/// fresh here (the data-fetch boundary) so they stay stable for the render's
/// lifetime (cheat-sheet §0: `RowId` identity must be stable across renders;
/// `use_table`'s init closure runs once).
fn build_day_rows(dto: &MonthLedgerDto) -> Vec<(RowId, DayRow)> {
    dto.days
        .iter()
        .map(|d: &DayLedgerDto| {
            let date_label = if d.date == "Pending" && !d.transactions.is_empty() {
                format!("Pending ({})", d.transactions.len())
            } else {
                d.date.clone()
            };
            (
                RowId::new(),
                DayRow {
                    date_label,
                    transactions: d.transactions.clone(),
                    total_income_f64: money_to_cell_f64(d.total_income),
                    total_expense_f64: money_to_cell_f64(d.total_expense),
                    day_net_f64: money_to_cell_f64(d.day_net),
                    running_total_f64: money_to_cell_f64(d.running_total),
                },
            )
        })
        .collect()
}

/// Build the child transaction rows for one day, plus the `RowId -> txn_id`
/// side-map the commit handler uses to resolve the server id (chorale `RowId`
/// has no from-UUID constructor, so we map it alongside).
fn build_txn_rows(
    transactions: &[LedgerTransactionDto],
) -> (Vec<(RowId, TxnRow)>, HashMap<RowId, String>) {
    let mut rows = Vec::with_capacity(transactions.len());
    let mut id_map = HashMap::with_capacity(transactions.len());
    for t in transactions {
        let row_id = RowId::new();
        id_map.insert(row_id, t.id.clone());
        rows.push((
            row_id,
            TxnRow {
                txn_id: t.id.clone(),
                date: parse_iso_date(&t.date),
                description: t
                    .local_name
                    .clone()
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| t.description.clone()),
                bank_description: t.description.clone(),
                category: t.category_name.clone().unwrap_or_default(),
                comment: t.comment.clone().unwrap_or_default(),
                amount_f64: money_to_cell_f64(t.amount),
                is_transfer: t.is_transfer,
                is_held: t.held_label.is_some(),
                is_split: t.is_split,
                counts_in_day_total: t.counts_in_day_total,
                status: t.status.clone(),
            },
        ));
    }
    (rows, id_map)
}

// ---------------------------------------------------------------------------
// The ledger screen
// ---------------------------------------------------------------------------

/// The month ledger — the primary authenticated screen (`SPEC §7`).
///
/// ### Manual QA notes (what Zach should see + click)
///
/// 1. On load the page fires `ensure_month` (lazy-init, idempotent) then fetches
///    the envelope summary + the daily ledger for the current month.
/// 2. **Envelope header**: a collapsible panel ("Envelope summary" with a
///    show/hide toggle) listing every category with Budgeted / Spent / Remaining
///    and, prominently, the **Rolling Other balance** (`SPEC §4.3`). Values are
///    `$1,234.56` / `-$42.00` exact-decimal currency. Click the toggle to
///    collapse/expand. (TODO visual-polish: colour negative Remaining red.)
/// 3. **Ledger**: a chorale table, ONE ROW PER DAY (Date + Day total). Click a
///    day's chevron (left column) to expand it.
/// 4. **Drill-down**: the expanded day shows a child table of that day's
///    transactions GROUPED BY CATEGORY; each category group header carries the
///    per-category daily subtotal (the amount `Sum`).
/// 5. **Inline edit — category**: click a transaction's Category cell -> a
///    native dropdown of your category names appears; pick one -> it commits
///    immediately (calls `update_transaction_inline`); the next render reflects
///    the move. Re-fetch (prev/next + back) to see the envelope spent shift.
/// 6. **Inline edit — comment**: click a Comment cell -> a text input; type +
///    Enter (or blur) commits. Esc cancels.
/// 7. **Read-only**: Date / Description / Amount cells are NOT editable (no
///    editor opens on click).
/// 8. **Month nav**: `< Prev` / `Next >` move the month; the label updates
///    immediately, the tables refetch.
/// 9. Money: inspect the network JSON — every amount is an exact decimal string,
///    no float (`BUDGET-MONEY-1`). The only f64 is inside chorale's cell render.
#[component]
#[must_use]
pub fn LedgerView() -> Element {
    let (init_year, init_month) = current_ym();
    let mut nav_year = use_signal(|| init_year);
    let mut nav_month = use_signal(|| init_month);
    let mut summary_open = use_signal(|| true);
    let mut refresh = use_signal(|| 0_u32);

    // Lazy-init the month (idempotent). Re-runs when (year, month) changes so an
    // un-initialised month also triggers a set-up attempt.
    let ensure = use_resource(move || async move {
        let _ = (nav_year(), nav_month());
        ensure_month().await
    });

    // Reactive fetches: envelope summary + daily ledger for the selected month.
    let summary = use_resource(move || {
        let (y, m, _) = (nav_year(), nav_month(), refresh());
        async move { get_envelope_summary(y, m).await }
    });
    let ledger = use_resource(move || {
        let (y, m, _) = (nav_year(), nav_month(), refresh());
        async move { get_month_ledger(y, m).await }
    });
    let mut session_guard = crate::use_session_guard();
    use_effect(move || {
        if let Some(Err(ref e)) = *summary.read() {
            let _ = session_guard.sign_out_if_unauthorized(e);
        }
        if let Some(Err(ref e)) = *ledger.read() {
            let _ = session_guard.sign_out_if_unauthorized(e);
        }
    });
    // Ledger data source (m0015): manual deletes are a CSV / Local-mode workaround,
    // hidden while Ledger Plaid mode is ON (PROC-HIDE-DEAD-END-1). Until the modes
    // load, assume CSV mode (the server still enforces the rule).
    let modes = use_resource(move || async move { get_data_source_modes().await });
    let allow_delete = !matches!(&*modes.read(), Some(Ok(m)) if m.ledger_plaid);

    let page_nav = use_navigator();
    let on_signout = move |()| {
        spawn(async move {
            let _ = logout().await;
            page_nav.push(Route::Login {});
        });
    };

    let (year, month) = (nav_year(), nav_month());
    let (py, pm) = prev_month(year, month);
    let (ny, nm) = next_month(year, month);
    let label = month_label(year, month);
    let summary_totals = match &*summary.read() {
        Some(Ok(dto)) if dto.month_exists => Some(dto.clone()),
        _ => None,
    };

    rsx! {
        div { class: "app-shell",
            NavBar { on_signout }

            main { class: "page-content",
                WindowControls {}
                h1 { class: "page-title", "Ledger" }

                MonthNavBar {
                    label,
                    on_prev: move |()| { nav_year.set(py); nav_month.set(pm); },
                    on_next: move |()| { nav_year.set(ny); nav_month.set(nm); },
                }

                if let Some(totals_dto) = summary_totals {
                    LedgerTotalsBar { dto: totals_dto }
                }

                BudgetAssistantPanel {
                    on_applied: move |()| {
                        let next = refresh().wrapping_add(1);
                        refresh.set(next);
                    },
                }

                if let Some(Err(e)) = &*ensure.read() {
                    p { class: "text-error", role: "alert",
                        "Warning: could not initialise month ({e})" }
                }

                {
                    match &*summary.read() {
                        None => rsx! { p { class: "loading-text", "Loading summary…" } },
                        Some(Err(e)) => rsx! {
                            p { class: "text-error", role: "alert", "Error loading summary: {e}" }
                        },
                        Some(Ok(dto)) => rsx! {
                            EnvelopeSummary { dto: dto.clone(), open: summary_open, on_toggle: move |()| {
                                let cur = summary_open();
                                summary_open.set(!cur);
                            } }
                        },
                    }
                }

                {
                    match &*ledger.read() {
                        None => rsx! { p { class: "loading-text", "Loading ledger…" } },
                        Some(Err(e)) => rsx! {
                            p { class: "text-error", role: "alert", "Error loading ledger: {e}" }
                            Link { to: Route::Login {}, "Return to login" }
                        },
                        Some(Ok(dto)) => {
                            // Keyed on a deterministic fingerprint of `dto` so `use_table`
                            // remounts when fresh server data actually arrives (not before
                            // the async refetch completes) and stays SSR/WASM hydration-safe.
                            let table_key = ledger_table_key(dto);
                            rsx! {
                                LedgerTable {
                                    key: "{table_key}-{allow_delete}",
                                    dto: dto.clone(),
                                    summary: summary.read().clone(),
                                    allow_delete,
                                    on_mutated: move |()| refresh.set(refresh().wrapping_add(1)),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn MonthNavBar(label: String, on_prev: EventHandler<()>, on_next: EventHandler<()>) -> Element {
    rsx! {
        div { class: "month-nav",
            button {
                class: "month-nav__btn",
                onclick: move |_| on_prev.call(()),
                "< Prev"
            }
            span { class: "month-nav__label", "{label}" }
            button {
                class: "month-nav__btn",
                onclick: move |_| on_next.call(()),
                "Next >"
            }
        }
    }
}

/// Top two-row totals card contrasting closed-only actual spend against total
/// committed spend (closed + assumed fixed bills + pending orders).
#[component]
fn LedgerTotalsBar(dto: EnvelopeSummaryDto) -> Element {
    let actual_spent_cls = if dto.actual_spent.is_negative() {
        "month-nav__total-val amount--negative"
    } else {
        "month-nav__total-val amount--positive"
    };
    let actual_rem_cls = if dto.actual_remaining.is_negative() {
        "month-nav__total-val amount--negative"
    } else {
        "month-nav__total-val amount--positive"
    };
    let committed_spent_cls = if dto.month_expenses.is_negative() {
        "month-nav__total-val amount--negative"
    } else {
        "month-nav__total-val amount--positive"
    };
    let committed_rem_cls = if dto.income_minus_expenses.is_negative() {
        "month-nav__total-val amount--negative"
    } else {
        "month-nav__total-val amount--positive"
    };
    rsx! {
        section { class: "ledger-totals-bar", aria_label: "Monthly spending totals",
            div { class: "ledger-totals-row",
                span { class: "ledger-totals-row__heading", "Actual (Closed Only)" }
                div { class: "ledger-totals-row__metrics",
                    span { class: "month-nav__total",
                        span { class: "envelope-rolling-label", "Spent:" }
                        span { class: "{actual_spent_cls}", "{fmt_currency(dto.actual_spent)}" }
                    }
                    span { class: "month-nav__total",
                        span { class: "envelope-rolling-label", "Remaining:" }
                        span { class: "{actual_rem_cls}", "{fmt_currency(dto.actual_remaining)}" }
                    }
                }
            }
            div { class: "ledger-totals-row ledger-totals-row--committed",
                span { class: "ledger-totals-row__heading", "Committed (Spent + Assumed + Pending)" }
                div { class: "ledger-totals-row__metrics",
                    span { class: "month-nav__total",
                        span { class: "envelope-rolling-label", "Committed:" }
                        span { class: "{committed_spent_cls}", "{fmt_currency(dto.month_expenses)}" }
                    }
                    span { class: "month-nav__total month-nav__total--highlight",
                        span { class: "envelope-rolling-label", "Total Remainder:" }
                        span { class: "{committed_rem_cls}", "{fmt_currency(dto.income_minus_expenses)}" }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Envelope-summary sub-component
// ---------------------------------------------------------------------------

#[component]
fn EnvelopeSummary(
    dto: EnvelopeSummaryDto,
    open: Signal<bool>,
    on_toggle: EventHandler<()>,
) -> Element {
    let is_open = open();
    // The rolling-Other balance is itself a negative number when in deficit — make it
    // visually distinct using the amount CSS classes.
    let rolling_class = if dto.rolling_other.as_decimal().is_sign_negative()
        && !dto.rolling_other.as_decimal().is_zero()
    {
        "envelope-rolling-value amount--negative"
    } else {
        "envelope-rolling-value"
    };
    let cat_count = dto.categories.len();
    let mut unused_open = use_signal(|| false);
    let (active_cats, unused_cats) = partition_envelope_categories(&dto.categories);
    let unused_count = unused_cats.len();
    rsx! {
        div { class: "envelope-header",
            // -- Collapse toggle bar (collapses category rows only; header + totals stay visible) --
            div {
                class: "envelope-toggle",
                onclick: move |_| on_toggle.call(()),
                div { class: "envelope-toggle__left",
                    span { class: "envelope-toggle__title", "Envelope summary" }
                    span { class: "envelope-toggle__hint",
                        if is_open {
                            "(hide {cat_count} categories)"
                        } else {
                            "(show {cat_count} categories)"
                        }
                    }
                }
                div { class: "envelope-toggle__right",
                    span { class: "envelope-rolling-label", "Rolling Other:" }
                    span { class: "{rolling_class}", "{fmt_currency(dto.rolling_other)}" }
                }
            }

            if !dto.month_exists {
                div { class: "banner--warn",
                    "Month not yet initialised. Navigate to the current month to trigger set-up."
                }
            } else if dto.categories.is_empty() {
                div { style: "padding: 0.75rem 1rem;", class: "text-muted",
                    "No categories for this month."
                }
            } else {
                // Key columns (phone width): Category, Budgeted and Remaining.
                // Actual (Closed) and Committed collapse; the totals bar above
                // the assistant still shows both spends.
                KeyColumnsToggle {}
                div { class: "envelope-table-wrap",
                    table { class: "envelope-table",
                        thead {
                            tr {
                                th { "Category" }
                                th { "Budgeted" }
                                th { class: "col-opt", "Actual (Closed)" }
                                th { class: "col-opt", "Committed" }
                                th { "Remaining" }
                            }
                        }
                        if is_open {
                            tbody {
                                for cat in active_cats.iter() {
                                    EnvelopeRow { cat: (*cat).clone() }
                                }
                                if unused_count > 0 {
                                    tr {
                                        class: "envelope-unused-toggle",
                                        onclick: move |_| {
                                            let cur = unused_open();
                                            unused_open.set(!cur);
                                        },
                                        td { colspan: "5",
                                            span {
                                                if unused_open() {
                                                    "▾ Unused / $0 committed categories ({unused_count}) — click to hide"
                                                } else {
                                                    "▸ Unused / $0 committed categories ({unused_count}) — click to show"
                                                }
                                            }
                                        }
                                    }
                                    if unused_open() {
                                        for cat in unused_cats.iter() {
                                            EnvelopeRow { cat: (*cat).clone() }
                                        }
                                    }
                                }
                            }
                        }
                        {
                            let (tot_budgeted, tot_actual, tot_spent, tot_remaining) =
                                compute_envelope_totals(&dto.categories);
                            let rem_class = if tot_remaining.is_negative() {
                                "amount amount--negative"
                            } else {
                                "amount amount--positive"
                            };
                            let actual_rem_class = if dto.actual_remaining.is_negative() {
                                "amount amount--negative"
                            } else {
                                "amount amount--positive"
                            };
                            let net_class = if dto.income_minus_expenses.is_negative() {
                                "amount amount--negative"
                            } else {
                                "amount amount--positive"
                            };
                            let received_total =
                                dto.budgeted_income_actual + dto.new_income_actual;
                            rsx! {
                                tfoot {
                                    tr { class: "envelope-row--total",
                                        td { "Category total (excl. Other)" }
                                        td { class: "amount", "{fmt_currency(tot_budgeted)}" }
                                        td { class: "amount col-opt", "{fmt_currency(tot_actual)}" }
                                        td { class: "amount col-opt", "{fmt_currency(tot_spent)}" }
                                        td { class: "{rem_class}", "{fmt_currency(tot_remaining)}" }
                                    }
                                    tr { class: "envelope-row--total",
                                        td { "Actual (Closed Only)" }
                                        td { class: "amount", "{fmt_currency(dto.effective_income)}" }
                                        td { class: "amount col-opt", "{fmt_currency(dto.actual_spent)}" }
                                        td { class: "amount text-muted col-opt", "—" }
                                        td { class: "{actual_rem_class}", "{fmt_currency(dto.actual_remaining)}" }
                                    }
                                    tr { class: "envelope-row--cashflow",
                                        td {
                                            "Committed (Spent + Assumed + Pending) "
                                            span { class: "envelope-toggle__hint",
                                                "(received {fmt_currency(received_total)})"
                                            }
                                        }
                                        td { class: "amount", "{fmt_currency(dto.effective_income)}" }
                                        td { class: "amount text-muted col-opt", "—" }
                                        td { class: "amount col-opt", "{fmt_currency(dto.month_expenses)}" }
                                        td { class: "{net_class}", "{fmt_currency(dto.income_minus_expenses)}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn EnvelopeRow(cat: EnvelopeCategoryDto) -> Element {
    let remaining_class =
        if cat.remaining.as_decimal().is_sign_negative() && !cat.remaining.as_decimal().is_zero() {
            "amount amount--negative"
        } else {
            "amount amount--positive"
        };
    let row_class = if cat.is_rollover {
        "envelope-row--rollover"
    } else {
        ""
    };
    let show_closed_sub = cat.actual_remaining != cat.remaining;
    rsx! {
        tr { class: "{row_class}",
            td {
                "{cat.name}"
                if cat.is_assumed_expense {
                    span { class: "settings-badge", "Assumed" }
                }
                if cat.is_rollover {
                    span { class: "settings-badge", "Rollover" }
                }
            }
            td { class: "amount", "{fmt_currency(cat.budgeted)}" }
            td { class: "amount col-opt", "{fmt_currency(cat.actual_spent)}" }
            td { class: "amount col-opt", "{fmt_currency(cat.spent)}" }
            td { class: "{remaining_class}",
                "{fmt_currency(cat.remaining)}"
                if show_closed_sub {
                    span { class: "envelope-rem-sub",
                        " ({fmt_currency(cat.actual_remaining)} closed)"
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Parent ledger table (day rows + detail_renderer mounting the child table)
// ---------------------------------------------------------------------------

const LEDGER_ACTION_MARK_TRANSFER: &str = "— Transfer / Card Payment (no expense) —";
const LEDGER_ACTION_DELETE: &str = "— Delete transaction —";
/// Undo held money, or a split payment (`docs/PLAID_SYNC_DESIGN.md` §2.11): the
/// row goes back to `/pending`. The server refuses it on any other row.
const LEDGER_ACTION_UNDO_SPLIT_HOLD: &str = "— Undo split / held money —";

#[component]
fn LedgerTable(
    dto: MonthLedgerDto,
    /// The summary fetch result, used to derive the category-name options for
    /// the inline Select editor (the child tables share one option list).
    summary: Option<Result<EnvelopeSummaryDto, ServerFnError>>,
    /// Fired after a category edit, transfer toggle, or delete so the parent
    /// refreshes both the Envelope Summary and Ledger tables.
    on_mutated: EventHandler<()>,
    /// `false` in Ledger Plaid mode: the "Delete transaction" row action is hidden.
    allow_delete: bool,
) -> Element {
    // Category-name options for the inline Select editor (cheat-sheet §3) AND the
    // name -> id resolution the commit handler needs (the Select editor commits a
    // category NAME; the server fn `update_transaction_inline` takes a category
    // id). Both derive from the envelope summary; empty until it loads (the
    // editor then offers no options, harmless).
    let (mut category_options, name_to_id): (Vec<String>, HashMap<String, String>) = match &summary
    {
        Some(Ok(s)) => (
            s.categories.iter().map(|c| c.name.clone()).collect(),
            s.categories
                .iter()
                .map(|c| (c.name.clone(), c.id.clone()))
                .collect(),
        ),
        _ => (vec![], HashMap::new()),
    };
    category_options.push(LEDGER_ACTION_MARK_TRANSFER.to_owned());
    category_options.push(LEDGER_ACTION_UNDO_SPLIT_HOLD.to_owned());
    if allow_delete {
        category_options.push(LEDGER_ACTION_DELETE.to_owned());
    }

    // Stable parent rows + the category options, captured into the table init.
    let day_rows = build_day_rows(&dto);
    let n_days = day_rows.len();
    let opts_for_detail = category_options.clone();
    let name_to_id_for_detail = name_to_id.clone();

    let table: UseTableHandle<DayRow> = use_table(move || {
        // Never paginate the day list (a month is <= 31 days).
        show_every_row(TableState::new(day_rows.clone(), day_columns()), n_days)
    });

    if dto.days.is_empty() {
        return rsx! {
            p { class: "text-muted", style: "margin-top: 0.5rem;",
                "No transactions yet for this month." }
        };
    }

    rsx! {
        KeyColumnsToggle {}
        // `.ledger-days` is the hook app.css uses to pin each day's header row
        // just below the day table's own header (the nested tables' sticky
        // headers would otherwise both pin to `top: 0`), see "Ledger: nested
        // sticky headers" in app.css.
        div { class: "ledger-days",
            Table {
                handle: table,
                sort_enabled: true,
                // Master/detail (cheat-sheet §1): Callback receiving the parent
                // DayRow by value; mounts the child transaction table.
                detail_renderer: Callback::new(move |day: DayRow| {
                    let opts = opts_for_detail.clone();
                    let name_to_id = name_to_id_for_detail.clone();
                    rsx! {
                        DayDetail {
                            transactions: day.transactions.clone(),
                            category_options: opts,
                            name_to_id,
                            on_mutated,
                        }
                    }
                }),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Child detail table (one day's transactions, grouped by category)
// ---------------------------------------------------------------------------

#[component]
fn DayDetail(
    transactions: Vec<LedgerTransactionDto>,
    category_options: Vec<String>,
    /// Category NAME -> id map, resolving the `Select` editor's committed name
    /// to the category id the inline-edit server function expects.
    name_to_id: HashMap<String, String>,
    on_mutated: EventHandler<()>,
) -> Element {
    if transactions.is_empty() {
        return rsx! {
            p { class: "text-muted", style: "margin: 0.5rem 0.75rem; font-size: 0.875rem;",
                "No pending orders yet — use Paste Pending on /pending or paste an order email into the Budget Assistant above."
            }
        };
    }

    let (txn_rows, id_map) = build_txn_rows(&transactions);
    let n = txn_rows.len();
    let opts = category_options.clone();

    let table: UseTableHandle<TxnRow> = use_table(move || {
        let mut s = show_every_row(
            TableState::new(txn_rows.clone(), txn_columns(opts.clone())),
            n,
        );
        // Grouping ON: group the child table by category (cheat-sheet §2). The
        // amount column's Sum aggregator yields the per-category subtotal.
        s.grouping = vec![ColumnId("category")];
        s
    });

    // Phone width + "Key columns" on: show only Description, Category, Amount.
    // Reads only the key-columns signals; the table signal is peeked, so the
    // write below never re-triggers this effect.
    let key_cols = use_key_columns();
    use_effect(move || {
        let active = key_cols.active();
        let mut sig = table.signal();
        let next = apply_ledger_key_columns(&sig.peek(), active);
        if let Some(next) = next {
            sig.set(next);
        }
    });

    // RowId -> txn_id resolution for the commit handler (chorale RowId has no
    // from-UUID constructor, so we keep the side-map built alongside the rows).
    let id_map = use_signal(|| id_map);
    // Category NAME -> id, for resolving the Select editor's committed name.
    let name_to_id = use_signal(|| name_to_id);
    // Surfaced inline when a server edit fails and the optimistic update reverts
    // (DRIFT_REPORT SHOULD-FIX #3, ARCH-STRUCTURED-ERRORS-1).
    let mut edit_error: Signal<Option<String>> = use_signal(|| None);

    let on_commit: EventHandler<CommittedEdit<TxnRow>> =
        EventHandler::new(move |edit: CommittedEdit<TxnRow>| {
            // Resolve the current row + the server id. Missing row or missing
            // id_map entry returns early instead of sending an empty UUID
            // (DRIFT_REPORT SHOULD-FIX #4).
            let current = table
                .signal()
                .read()
                .rows
                .iter()
                .find(|(id, _)| *id == edit.row_id)
                .map(|(_, r)| r.clone());
            let Some(prev_row) = current else {
                return;
            };
            let Some(txn_id) = id_map.read().get(&edit.row_id).cloned() else {
                return;
            };

            // Special inline row actions from the Category selector:
            // Mark as Transfer (cash-flow tracked, $0 expense impact) or Delete.
            if edit.column_id.0 == "category" && edit.value == LEDGER_ACTION_MARK_TRANSFER {
                edit_error.set(None);
                spawn(async move {
                    match set_transaction_transfer(txn_id, true).await {
                        Ok(()) => on_mutated.call(()),
                        Err(err) => {
                            edit_error.set(Some(format!("Could not mark as transfer: {err}")));
                        }
                    }
                });
                return;
            }
            if edit.column_id.0 == "category" && edit.value == LEDGER_ACTION_UNDO_SPLIT_HOLD {
                edit_error.set(None);
                spawn(async move {
                    match undo_split_or_hold(txn_id).await {
                        Ok(()) => on_mutated.call(()),
                        Err(err) => edit_error.set(Some(format!("Could not undo: {err}"))),
                    }
                });
                return;
            }
            if edit.column_id.0 == "category" && edit.value == LEDGER_ACTION_DELETE {
                edit_error.set(None);
                spawn(async move {
                    match delete_ledger_transaction(txn_id).await {
                        Ok(()) => on_mutated.call(()),
                        Err(err) => {
                            edit_error.set(Some(format!("Could not delete transaction: {err}")));
                        }
                    }
                });
                return;
            }

            let Some((next_row, req)) = plan_inline_edit(
                &prev_row,
                &txn_id,
                edit.column_id.0,
                &edit.value,
                &name_to_id.read(),
            ) else {
                return;
            };

            edit_error.set(None);
            table.update_row(edit.row_id, next_row);

            let row_id = edit.row_id;
            let edited_col = edit.column_id.0;
            spawn(async move {
                match update_transaction_inline(req).await {
                    Ok(_) => {
                        if edited_col == "category" {
                            on_mutated.call(());
                        }
                    }
                    Err(err) => {
                        // Revert ONLY the column that failed on the current row so
                        // an in-flight edit to another column is not clobbered.
                        let latest = table
                            .signal()
                            .read()
                            .rows
                            .iter()
                            .find(|(id, _)| *id == row_id)
                            .map(|(_, r)| r.clone());
                        if let Some(mut reverted) = latest {
                            match edited_col {
                                "category" => reverted.category = prev_row.category,
                                "comment" => reverted.comment = prev_row.comment,
                                "description" => reverted.description = prev_row.description,
                                _ => {}
                            }
                            table.update_row(row_id, reverted);
                        }
                        edit_error.set(Some(format!("Could not save edit: {err}")));
                    }
                }
            });
        });

    rsx! {
        div { class: "day-detail",
            if let Some(msg) = edit_error.read().clone() {
                div { class: "banner--warn inline-error", role: "alert",
                    span { "{msg}" }
                    button {
                        class: "btn--ghost",
                        onclick: move |_| edit_error.set(None),
                        "Dismiss"
                    }
                }
            }
            Table {
                handle: table,
                inline: true,
                on_commit_edit: on_commit,
            }
        }
    }
}

/// Pure inline-edit planner extracted for regression testing
/// (`DRIFT_REPORT` SHOULD-FIX #3/#4, `PROC-REGRESSION-TEST-1`).
///
/// Rejects an empty `txn_id`, an unknown column, or an unknown category name
/// so malformed requests never leave the client.
fn plan_inline_edit(
    prev_row: &TxnRow,
    txn_id: &str,
    column_id: &str,
    new_value: &str,
    name_to_id: &HashMap<String, String>,
) -> Option<(TxnRow, InlineEditRequest)> {
    if txn_id.trim().is_empty() {
        return None;
    }
    let mut next_row = prev_row.clone();
    let mut req = InlineEditRequest {
        transaction_id: txn_id.to_owned(),
        category_id: None,
        comment: None,
        local_name: None,
    };
    match column_id {
        "category" => {
            let cat_id = name_to_id.get(new_value)?.clone();
            new_value.clone_into(&mut next_row.category);
            req.category_id = Some(cat_id);
        }
        "comment" => {
            new_value.clone_into(&mut next_row.comment);
            req.comment = Some(new_value.to_owned());
        }
        "description" => {
            // A blank name shows the bank's text again (the server clears it).
            next_row.description = if new_value.trim().is_empty() {
                prev_row.bank_description.clone()
            } else {
                new_value.trim().to_owned()
            };
            req.local_name = Some(new_value.to_owned());
        }
        _ => return None,
    }
    Some((next_row, req))
}

/// Partition envelope categories into active/committed rows (budgeted, spent,
/// or rollover bucket) vs. unused `$0.00` rows (e.g. travel sub-categories in
/// non-travel months) so unused rows can collapse separately at the bottom.
fn partition_envelope_categories(
    categories: &[EnvelopeCategoryDto],
) -> (Vec<&EnvelopeCategoryDto>, Vec<&EnvelopeCategoryDto>) {
    let mut active = Vec::new();
    let mut unused = Vec::new();
    for cat in categories {
        if cat.is_rollover
            || !cat.budgeted.is_zero()
            || !cat.actual_spent.is_zero()
            || !cat.spent.is_zero()
        {
            active.push(cat);
        } else {
            unused.push(cat);
        }
    }
    (active, unused)
}

/// Sum exact `Decimal` budgeted / spent / remaining totals across the month's
/// non-rollover categories (`BUDGET-MONEY-1`, `BUDGET-ROLLOVER-INTEGRITY-1`).
///
/// The rollover ("Other") bucket's `spent` carries cumulative prior-month
/// carryover and is already displayed separately as "Rolling Other", so it is
/// excluded here to avoid distorting single-month totals.
fn compute_envelope_totals(
    categories: &[EnvelopeCategoryDto],
) -> (
    budget_domain::Money,
    budget_domain::Money,
    budget_domain::Money,
    budget_domain::Money,
) {
    let mut budgeted = budget_domain::Money::ZERO;
    let mut actual_spent = budget_domain::Money::ZERO;
    let mut spent = budget_domain::Money::ZERO;
    let mut remaining = budget_domain::Money::ZERO;
    for cat in categories {
        if cat.is_rollover {
            continue;
        }
        budgeted += cat.budgeted;
        actual_spent += cat.actual_spent;
        spent += cat.spent;
        remaining += cat.remaining;
    }
    (budgeted, actual_spent, spent, remaining)
}

/// Deterministic FNV-1a fingerprint for `LedgerTable`'s Dioxus `key`.
///
/// Keying `LedgerTable` on the actual data in `MonthLedgerDto` guarantees that
/// `chorale_dioxus::use_table` remounts once the updated server response arrives
/// (e.g. after confirming a Budget Assistant placeholder) rather than remounting
/// prematurely on a signal bump while the old DTO is still displayed.
fn ledger_table_key(dto: &MonthLedgerDto) -> String {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(FNV_PRIME);
    };

    feed(&dto.year.to_le_bytes());
    feed(&dto.month.to_le_bytes());
    feed(&[u8::from(dto.month_exists)]);
    feed(dto.month_total_expense.as_decimal().to_string().as_bytes());
    feed(&(dto.days.len() as u64).to_le_bytes());
    for day in &dto.days {
        feed(day.date.as_bytes());
        feed(day.total_income.as_decimal().to_string().as_bytes());
        feed(day.total_expense.as_decimal().to_string().as_bytes());
        feed(day.day_net.as_decimal().to_string().as_bytes());
        feed(day.running_total.as_decimal().to_string().as_bytes());
        feed(&(day.transactions.len() as u64).to_le_bytes());
        for txn in &day.transactions {
            feed(txn.id.as_bytes());
            feed(txn.status.as_bytes());
            feed(txn.amount.as_decimal().to_string().as_bytes());
            feed(txn.category_name.as_deref().unwrap_or("").as_bytes());
            feed(txn.comment.as_deref().unwrap_or("").as_bytes());
            feed(txn.local_name.as_deref().unwrap_or("").as_bytes());
        }
    }
    format!("{}-{}-{hash:016x}", dto.year, dto.month)
}

/// A ledger table shows every row at once: no pages, so no pager footer.
///
/// Chorale's infinite-scroll mode with one batch the size of the whole row set
/// loads everything up front, and in that mode chorale draws no footer at all
/// (a "Load more" line appears only if rows were left unloaded, which this
/// batch size rules out). Owner decision 2026-12-11: ledger tables are never
/// long enough to need paging. This replaced a CSS rule that hid the
/// dead-end "‹ 1 ›" pager on each day's table.
fn show_every_row<T: Clone>(mut state: TableState<T>, rows: usize) -> TableState<T> {
    state.page_size = rows.max(1);
    set_pagination_mode(&state, PaginationMode::InfiniteScroll)
}

#[cfg(test)]
mod show_every_row_tests {
    use chorale_core::{PaginationMode, TableState};

    use super::show_every_row;

    #[test]
    fn every_row_is_loaded_and_nothing_is_left_to_page() {
        let s: TableState<u32> = show_every_row(TableState::new(Vec::new(), Vec::new()), 37);
        assert_eq!(s.pagination_mode, PaginationMode::InfiniteScroll);
        assert_eq!(s.page_size, 37);
        assert_eq!(s.loaded_row_count, 37);
    }

    #[test]
    fn an_empty_table_still_gets_a_valid_batch() {
        let s: TableState<u32> = show_every_row(TableState::new(Vec::new(), Vec::new()), 0);
        assert_eq!(s.page_size, 1);
    }
}

#[cfg(test)]
mod inline_edit_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn sample_row() -> TxnRow {
        TxnRow {
            txn_id: "txn-1".to_owned(),
            date: chrono::NaiveDate::from_ymd_opt(2026, 7, 1).unwrap(),
            description: "Trader Joe's".to_owned(),
            bank_description: "TRADER JOE S #552".to_owned(),
            category: "Groceries".to_owned(),
            comment: "weekly run".to_owned(),
            amount_f64: -45.50,
            is_transfer: false,
            is_held: false,
            is_split: false,
            counts_in_day_total: true,
            status: "settled".to_owned(),
        }
    }

    #[test]
    fn key_columns_hide_date_type_comment_and_restore_them() {
        let rows = vec![(RowId::new(), sample_row())];
        let base = TableState::new(rows, txn_columns(vec!["Groceries".to_owned()]));

        // Desktop mount: nothing to change, so no redundant write.
        assert!(apply_ledger_key_columns(&base, false).is_none());

        let compact = apply_ledger_key_columns(&base, true).expect("compact changes state");
        for id in LEDGER_OPTIONAL_COLUMNS {
            assert!(!compact.is_column_visible(ColumnId(id)), "{id} hidden");
        }
        for (id, w) in LEDGER_KEY_COLUMN_WIDTHS {
            assert!(compact.is_column_visible(ColumnId(id)), "{id} kept");
            assert_eq!(compact.column_widths.get(&ColumnId(id)).copied(), Some(w));
        }
        // Applying the same setting again is a no-op.
        assert!(apply_ledger_key_columns(&compact, true).is_none());

        let full = apply_ledger_key_columns(&compact, false).expect("lifting changes state");
        for id in LEDGER_OPTIONAL_COLUMNS {
            assert!(full.is_column_visible(ColumnId(id)), "{id} back");
        }
        assert!(
            full.column_widths.is_empty(),
            "widths back to initial_width"
        );
        assert!(apply_ledger_key_columns(&full, false).is_none());
    }

    #[test]
    fn group_sum_adds_only_rows_in_the_day_total() {
        // The split sublet day: payment (excluded), rent part (income, not in
        // the day total), held deposit and its held return (excluded), plus one
        // ordinary expense that counts.
        let row = |amount: f64, counts: bool| TxnRow {
            amount_f64: amount,
            counts_in_day_total: counts,
            ..sample_row()
        };
        let rows = [
            row(3308.71, false),
            row(678.71, false),
            row(2630.0, false),
            row(-2630.0, false),
            row(-45.5, true),
        ];
        let refs: Vec<&TxnRow> = rows.iter().collect();
        match counted_sum(&refs) {
            CellValue::Float(v) => assert!((v - -45.5).abs() < 1e-9, "{v}"),
            other => panic!("expected a float, got {other:?}"),
        }

        // A group of only excluded rows (e.g. one transfer) sums to +0.0, not
        // -0.0, so its header reads "$0.00" rather than "$-0.00".
        let excluded = [row(-2.78, false)];
        let refs: Vec<&TxnRow> = excluded.iter().collect();
        match counted_sum(&refs) {
            CellValue::Float(v) => assert!(v == 0.0 && v.is_sign_positive(), "{v}"),
            other => panic!("expected a float, got {other:?}"),
        }
    }

    #[test]
    fn rejects_empty_transaction_id() {
        let mut cats = HashMap::new();
        cats.insert("Dining".to_owned(), "cat-2".to_owned());
        assert!(plan_inline_edit(&sample_row(), "", "category", "Dining", &cats).is_none());
        assert!(plan_inline_edit(&sample_row(), "   ", "comment", "updated", &cats).is_none());
    }

    #[test]
    fn rejects_unknown_category_and_unknown_column() {
        let mut cats = HashMap::new();
        cats.insert("Dining".to_owned(), "cat-2".to_owned());
        assert!(
            plan_inline_edit(&sample_row(), "txn-1", "category", "Nonexistent", &cats).is_none()
        );
        assert!(plan_inline_edit(&sample_row(), "txn-1", "amount", "0", &cats).is_none());
    }

    #[test]
    fn renaming_sets_only_the_local_name_and_blank_restores_the_bank_text() {
        let cats = HashMap::new();
        let prev = sample_row();
        let (next, req) =
            plan_inline_edit(&prev, "txn-1", "description", " Microsoft 365 ", &cats).unwrap();
        assert_eq!(next.description, "Microsoft 365");
        assert_eq!(
            next.bank_description, prev.bank_description,
            "bank text untouched"
        );
        assert_eq!(req.local_name.as_deref(), Some(" Microsoft 365 "));
        assert!(req.category_id.is_none() && req.comment.is_none());

        let (cleared, req) = plan_inline_edit(&next, "txn-1", "description", "", &cats).unwrap();
        assert_eq!(cleared.description, prev.bank_description);
        assert_eq!(req.local_name.as_deref(), Some(""));
    }

    #[test]
    fn plans_valid_category_and_comment_edits_preserving_prev_for_rollback() {
        let mut cats = HashMap::new();
        cats.insert("Dining".to_owned(), "cat-2".to_owned());
        let prev = sample_row();

        let (next, req) = plan_inline_edit(&prev, "txn-1", "category", "Dining", &cats).unwrap();
        assert_eq!(prev.category, "Groceries");
        assert_eq!(next.category, "Dining");
        assert_eq!(req.transaction_id, "txn-1");
        assert_eq!(req.category_id.as_deref(), Some("cat-2"));
        assert!(req.comment.is_none());

        let (next_c, req_c) = plan_inline_edit(&prev, "txn-1", "comment", "lunch", &cats).unwrap();
        assert_eq!(next_c.comment, "lunch");
        assert_eq!(req_c.comment.as_deref(), Some("lunch"));
        assert!(req_c.category_id.is_none());
    }

    #[test]
    fn compute_envelope_totals_sums_exact_decimals() {
        use budget_domain::Money;
        use rust_decimal::Decimal;

        let m = |s: &str| Money::from_decimal(s.parse::<Decimal>().unwrap());
        let rows = vec![
            EnvelopeCategoryDto {
                id: "1".to_owned(),
                name: "Rent".to_owned(),
                budgeted: m("3000.00"),
                actual_spent: m("0.00"),
                actual_remaining: m("3000.00"),
                spent: m("-3000.00"),
                remaining: m("0.00"),
                is_rollover: false,
                is_assumed_expense: true,
            },
            EnvelopeCategoryDto {
                id: "2".to_owned(),
                name: "Groceries".to_owned(),
                budgeted: m("500.00"),
                actual_spent: m("-362.35"),
                actual_remaining: m("137.65"),
                spent: m("-412.35"),
                remaining: m("87.65"),
                is_rollover: false,
                is_assumed_expense: false,
            },
            // Rollover bucket carries cumulative prior-month carryover (+$500)
            // and must be excluded from single-month totals.
            EnvelopeCategoryDto {
                id: "3".to_owned(),
                name: "Other".to_owned(),
                budgeted: m("400.00"),
                actual_spent: m("500.00"),
                actual_remaining: m("900.00"),
                spent: m("500.00"),
                remaining: m("900.00"),
                is_rollover: true,
                is_assumed_expense: false,
            },
        ];
        let (budgeted, actual, spent, remaining) = compute_envelope_totals(&rows);
        assert_eq!(budgeted, m("3500.00"));
        assert_eq!(actual, m("-362.35"));
        assert_eq!(spent, m("-3412.35"));
        assert_eq!(remaining, m("87.65"));
    }

    #[test]
    fn ledger_table_key_changes_when_new_day_or_placeholder_arrives() {
        use budget_domain::Money;
        use rust_decimal::Decimal;

        let m = |s: &str| Money::from_decimal(s.parse::<Decimal>().unwrap());
        let base = MonthLedgerDto {
            year: 2026,
            month: 12,
            month_exists: true,
            days: vec![DayLedgerDto {
                date: "2026-12-01".to_owned(),
                total_income: Money::ZERO,
                total_expense: m("-2584.30"),
                day_net: m("-2584.30"),
                running_total: m("-2584.30"),
                transactions: vec![],
            }],
            month_total_expense: m("-2584.30"),
        };

        let mut updated = base.clone();
        updated.days.push(DayLedgerDto {
            date: "2026-12-15".to_owned(),
            total_income: Money::ZERO,
            total_expense: m("-450.00"),
            day_net: m("-450.00"),
            running_total: m("-3034.30"),
            transactions: vec![],
        });
        updated.month_total_expense = m("-3034.30");

        assert_eq!(ledger_table_key(&base), ledger_table_key(&base));
        assert_ne!(ledger_table_key(&base), ledger_table_key(&updated));
    }
}
