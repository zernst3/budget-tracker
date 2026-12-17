//! The Cash flow page (`/cash-flow`), current month only.
//!
//! Three read-only sections, all computed server-side by
//! `budget_domain::cash_flow::build_cash_flow`:
//!
//! 1. **Accounts**: posted balance, pending out and in, available (the bank's
//!    figure, or posted minus pending out marked "computed"), last sync,
//!    reserved accounts marked, and a total row.
//! 2. **This month**: money in (posted income, refunds, transfers in), money
//!    out (spending, card payments, transfers out) and the net change. Card
//!    payments are cash leaving, never spending. Untriaged rows show as
//!    "Unclassified". The ledger has no per-line filter yet, so each line
//!    opens to list its own rows here.
//! 3. **After pending clears**: posted minus pending out. Pending inflows are
//!    listed, marked "not counted until it posts", and never added.
//!
//! Styling reuses the app's table and badge classes (`envelope-table`,
//! `table-scroll`, `badge-mini`, `badge--pending`), so the XP theme and the
//! phone "Key columns" switch (`col-opt`) apply without new CSS
//! (`RUST-DIOXUS-14`).

use dioxus::prelude::*;

use budget_domain::Money;

use crate::Route;
use crate::components::{KeyColumnsToggle, NavBar, WindowControls};
use crate::services::{
    AfterPendingDto, CashAccountDto, CashFlowDto, FlowLineDto, FlowTxnDto, get_cash_flow, logout,
};
use crate::views::ledger::fmt_currency;

/// The `/cash-flow` page.
#[component]
#[must_use]
pub fn CashFlowView() -> Element {
    let page_nav = use_navigator();
    let on_signout = move |()| {
        spawn(async move {
            let _ = logout().await;
            page_nav.push(Route::Login {});
        });
    };
    let report = use_resource(get_cash_flow);
    let mut session_guard = crate::use_session_guard();
    use_effect(move || {
        if let Some(Err(ref e)) = *report.read() {
            let _ = session_guard.sign_out_if_unauthorized(e);
        }
    });

    let body = match &*report.read() {
        None => rsx! { p { class: "loading-text", "Loading cash flow…" } },
        Some(Err(e)) => rsx! {
            p { class: "text-error", role: "alert", "Could not load cash flow: {e}" }
        },
        Some(Ok(dto)) => rsx! { CashFlowBody { dto: dto.clone() } },
    };

    rsx! {
        div { class: "app-shell",
            NavBar { on_signout }
            main { class: "page-content cash-flow",
                WindowControls {}
                h1 { class: "page-title", "Cash flow" }
                {body}
            }
        }
    }
}

#[component]
fn CashFlowBody(dto: CashFlowDto) -> Element {
    rsx! {
        p { class: "text-muted",
            "{dto.month_label}. Bank accounts only. Income counts once it posts; card payments are money out, not spending."
        }
        for w in dto.warnings.iter() {
            p { key: "{w}", class: "banner--warn", role: "status", "{w}" }
        }
        AccountsSection { dto: dto.clone() }
        MonthSection { dto: dto.clone() }
        AfterPendingSection { ap: dto.after_pending.clone() }
    }
}

// ---------------------------------------------------------------------------
// Section 1: Accounts
// ---------------------------------------------------------------------------

fn money_cell(m: Option<Money>) -> String {
    m.map_or_else(|| "—".to_owned(), fmt_currency)
}

fn amount_class(m: Money) -> &'static str {
    if m.is_negative() {
        "amount amount--negative"
    } else {
        "amount"
    }
}

#[component]
fn AccountRow(row: CashAccountDto) -> Element {
    rsx! {
        tr {
            td {
                "{row.label}"
                if row.reserved {
                    span { class: "badge-mini", title: "Emergency fund: reserved, not for spending", "Reserved" }
                }
                if !row.linked {
                    div { class: "cell-sub", "No linked account, so its pending money is not known" }
                }
                if row.posted.is_none() {
                    div { class: "cell-sub", "No balance on file yet" }
                }
            }
            td { class: "amount", "{money_cell(row.posted)}" }
            td { class: "amount col-opt",
                "{fmt_currency(row.pending_out)}"
                if row.pending_out_listed > row.pending_out {
                    div {
                        class: "cell-sub",
                        title: "Plaid still lists these as pending, but the bank's balance already has them taken out, so they are not subtracted again",
                        "{fmt_currency(row.pending_out_listed - row.pending_out)} listed pending, already in the bank's balance"
                    }
                }
            }
            td { class: "amount col-opt",
                "{fmt_currency(row.pending_in)}"
            }
            td { class: "amount",
                "{money_cell(row.available)}"
                if row.available_computed {
                    span {
                        class: "badge-mini badge-mini--est",
                        title: "The bank did not report one: posted minus pending out",
                        "computed"
                    }
                }
            }
            td { class: "col-opt text-muted",
                "{row.last_synced.clone().unwrap_or_else(|| \"—\".to_owned())}"
            }
        }
    }
}

#[component]
fn AccountsHead() -> Element {
    rsx! {
        thead {
            tr {
                th { scope: "col", "Account" }
                th { scope: "col", "Posted" }
                th { scope: "col", class: "col-opt", "Pending out" }
                th { scope: "col", class: "col-opt", "Pending in" }
                th { scope: "col", "Available" }
                th { scope: "col", class: "col-opt", "Last synced" }
            }
        }
    }
}

#[component]
fn AccountsSection(dto: CashFlowDto) -> Element {
    let t = dto.totals.clone();
    rsx! {
        section { class: "portfolio-card", aria_label: "Accounts",
            h2 { "Accounts" }
            KeyColumnsToggle {}
            if dto.accounts.is_empty() {
                p { class: "text-muted", "No checking or savings accounts yet. Pull from your bank or import a CSV first." }
            } else {
                div { class: "table-scroll",
                    table { class: "envelope-table",
                        AccountsHead {}
                        tbody {
                            for row in dto.accounts.iter() {
                                AccountRow { key: "{row.label}", row: row.clone() }
                            }
                            tr { class: "envelope-row--total",
                                td { "Total" }
                                td { class: "amount", "{fmt_currency(t.posted)}" }
                                td { class: "amount col-opt", "{fmt_currency(t.pending_out)}" }
                                td { class: "amount col-opt", "{fmt_currency(t.pending_in)}" }
                                td { class: "amount", "{fmt_currency(t.available)}" }
                                td { class: "col-opt" }
                            }
                            if !t.reserved_posted.is_zero() {
                                tr {
                                    td { "Of which reserved" }
                                    td { class: "amount", "{fmt_currency(t.reserved_posted)}" }
                                    td { class: "col-opt" }
                                    td { class: "col-opt" }
                                    td {}
                                    td { class: "col-opt" }
                                }
                            }
                        }
                    }
                }
                p { class: "text-muted",
                    "Pending in is shown but never counted: a deposit is not yours to spend until it posts. "
                    "\"Computed\" means the bank gave no available figure, so it is posted minus pending out. "
                    "When the bank does give one, pending out is what the bank is still holding (posted minus available): "
                    "a charge the bank has already taken out is not counted twice while Plaid still lists it as pending."
                }
                if t.accounts_without_balance > 0 {
                    p { class: "text-muted",
                        "{t.accounts_without_balance} account(s) have no balance on file and are left out of the total."
                    }
                }
            }
            if !dto.other_balances.is_empty() {
                h3 { "Other cash balances" }
                p { class: "text-muted",
                    "Balances on file that match no checking or savings account (for example a brokerage's cash). Not in the totals above."
                }
                div { class: "table-scroll",
                    table { class: "envelope-table",
                        AccountsHead {}
                        tbody {
                            for row in dto.other_balances.iter() {
                                AccountRow { key: "{row.label}", row: row.clone() }
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Section 2: This month
// ---------------------------------------------------------------------------

/// Unclassified and held-money lines show only when they have rows; the main
/// lines always show, so a zero is visible.
fn line_visible(l: &FlowLineDto) -> bool {
    !l.rows.is_empty() || !(l.unclassified || l.key.starts_with("held"))
}

#[component]
fn TxnList(rows: Vec<FlowTxnDto>) -> Element {
    rsx! {
        ul { class: "cash-flow__rows",
            for r in rows.iter() {
                li { key: "{r.id}",
                    span { class: "text-muted", "{r.date} " }
                    "{r.name} "
                    span { class: amount_class(r.amount), "{fmt_currency(r.amount)}" }
                    if let Some(acct) = &r.account {
                        span { class: "cell-sub", " · {acct}" }
                    }
                }
            }
        }
    }
}

#[component]
fn FlowRow(line: FlowLineDto) -> Element {
    let shown = if line.money_in {
        line.total
    } else {
        -line.total
    };
    let n = line.rows.len();
    rsx! {
        tr {
            td {
                if n == 0 {
                    "{line.label}"
                    div { class: "cell-sub", "{line.hint}" }
                } else {
                    details {
                        summary {
                            "{line.label} "
                            span { class: "text-muted", "({n})" }
                            if line.unclassified {
                                span { class: "badge-mini badge-mini--est", "Unclassified" }
                            }
                        }
                        div { class: "cell-sub", "{line.hint}" }
                        TxnList { rows: line.rows.clone() }
                    }
                }
            }
            td { class: amount_class(shown), "{fmt_currency(shown)}" }
        }
    }
}

#[component]
fn MonthSection(dto: CashFlowDto) -> Element {
    let ins: Vec<FlowLineDto> = dto
        .lines
        .iter()
        .filter(|l| l.money_in && line_visible(l))
        .cloned()
        .collect();
    let outs: Vec<FlowLineDto> = dto
        .lines
        .iter()
        .filter(|l| !l.money_in && line_visible(l))
        .cloned()
        .collect();
    rsx! {
        section { class: "portfolio-card", aria_label: "This month",
            h2 { "This month" }
            div { class: "table-scroll",
                table { class: "envelope-table",
                    thead {
                        tr {
                            th { scope: "col", "Money in" }
                            th { scope: "col", "Amount" }
                        }
                    }
                    tbody {
                        for line in ins {
                            FlowRow { key: "{line.key}", line }
                        }
                        tr { class: "envelope-row--total",
                            td { "Total in" }
                            td { class: "amount", "{fmt_currency(dto.money_in)}" }
                        }
                    }
                    thead {
                        tr {
                            th { scope: "col", "Money out" }
                            th { scope: "col", "Amount" }
                        }
                    }
                    tbody {
                        for line in outs {
                            FlowRow { key: "{line.key}", line }
                        }
                        tr { class: "envelope-row--total",
                            td { "Total out" }
                            td { class: "amount amount--negative", "{fmt_currency(-dto.money_out)}" }
                        }
                        tr { class: "envelope-row--total",
                            td { "Net change" }
                            td { class: amount_class(dto.net_change), "{fmt_currency(dto.net_change)}" }
                        }
                    }
                }
            }
            if !dto.ledger_filter_supported {
                p { class: "text-muted",
                    "The ledger cannot be filtered to one line yet, so tap a line to see its rows here. "
                    Link { to: Route::LedgerView {}, "Open the ledger" }
                    " for the whole month."
                }
            }
            if dto.rows_without_account > 0 {
                p { class: "text-muted",
                    "{dto.rows_without_account} posted row(s) this month have no account and are not shown."
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Section 3: After pending clears
// ---------------------------------------------------------------------------

#[component]
fn AfterPendingSection(ap: AfterPendingDto) -> Element {
    rsx! {
        section { class: "portfolio-card", aria_label: "After pending clears",
            h2 { "After pending clears" }
            div { class: "table-scroll",
                table { class: "envelope-table",
                    tbody {
                        tr {
                            td { "Posted balances" }
                            td { class: "amount", "{fmt_currency(ap.posted)}" }
                        }
                        tr {
                            td { "Pending money out" }
                            td { class: "amount amount--negative", "{fmt_currency(-ap.pending_out)}" }
                        }
                        tr { class: "envelope-row--total",
                            td { "Expected cash" }
                            td { class: amount_class(ap.expected_cash), "{fmt_currency(ap.expected_cash)}" }
                        }
                        if ap.has_reserved {
                            tr {
                                td { "Expected cash, not counting reserved accounts" }
                                td {
                                    class: amount_class(ap.expected_cash_excluding_reserved),
                                    "{fmt_currency(ap.expected_cash_excluding_reserved)}"
                                }
                            }
                        }
                    }
                }
            }
            if !ap.pending_inflows.is_empty() {
                h3 {
                    "Pending money in "
                    span { class: "badge--pending", "not counted until it posts" }
                }
                p { class: "text-muted",
                    "{fmt_currency(ap.pending_inflows_total)} is on its way in. It is not in Expected cash."
                }
                TxnList { rows: ap.pending_inflows.clone() }
            }
            if !ap.unassigned_pending_out.is_empty() {
                h3 { "Pending charges with no account" }
                p { class: "text-muted",
                    "These may be on a card rather than a bank account, so they are not in Expected cash. If they all come out of your bank accounts: "
                    strong { "{fmt_currency(ap.expected_cash_if_unassigned_from_bank)}" }
                    "."
                }
                TxnList { rows: ap.unassigned_pending_out.clone() }
            }
        }
    }
}
