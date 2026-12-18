//! The PENDING TRIAGE screen + Pull button (`SPEC §7`) — FRONTEND-2.
//!
//! The transaction-intake screen. Newly-pulled SETTLED transactions land here
//! (`status = 'settled'` AND `category_id IS NULL`); the user assigns each one a
//! category, an optional comment, and exactly ONE treatment, then submits. A
//! successful submit triages the row atomically (`SERVICE-TX-1`) and the row
//! leaves the inbox.
//!
//! ## Structure (`SPEC §7`)
//!
//!   - A **"Pull" button** (top): calls the BACKEND-3 [`pull`] server function
//!     (the Plaid cursor sync, `SPEC §6`), then refreshes the inbox. It reports
//!     how many rows were added / modified / removed and the resulting inbox size.
//!     When Plaid is not configured on the deployment the server returns 503 and
//!     the button surfaces a clear message (the inbox still works over existing
//!     rows).
//!   - A **form-per-row triage list** of the Pending inbox ([`get_pending_inbox`]).
//!     Each row shows date / amount / description (read-only) and three inputs:
//!       * **Category** — a plain Dioxus `<select>` over the user's category names
//!         (resolved to a category id on submit). Required.
//!       * **Comment** — a free-text `<input>` (optional).
//!       * **Treatment** — a `<select>` choosing one of the three `SPEC §4.9`
//!         paths, with treatment-specific sub-inputs revealed conditionally:
//!           - **Pay directly** (DEFAULT) — a normal in-month expense; no fund.
//!           - **Pay from savings** — a fund DRAW; reveals a fund `<select>`
//!             (any fund).
//!           - **Spread over N months** — buffer-financed (D7); reveals a *buffer*
//!             fund `<select>` + a months `<input type=number min=1>`.
//!
//! ### Why a form-per-row, not a chorale editable table (documented decision)
//!
//! The prompt allows either a chorale editable `Table` or a plain Dioxus form.
//! Triage needs a treatment selector whose sub-fields (fund picker, months) appear
//! conditionally on the chosen treatment, plus a per-row submit. That conditional,
//! multi-field, validated-on-submit shape maps cleanly onto plain Dioxus `<select>`
//! / `<input>` elements; squeezing it into chorale's per-cell `EditorKind` (one
//! committed value per cell, no cross-cell conditional reveal) would fight the API.
//! The chorale in-table `EditorKind::Select` IS used on the ledger screen
//! (`views::ledger`) where the two editable fields are independent single-value
//! cells — the right tool there. Here the form is the cleaner fit.
//!
//! ## Treatment -> BACKEND-3 path mapping (`SPEC §4.9`)
//!
//! The UI [`TreatmentChoice`] maps to the wire [`TreatmentDto`] the
//! [`triage_transaction`] server function consumes, which the
//! `budget_app_services::TriageService` maps to its `Treatment` enum:
//!
//! | UI choice              | `TreatmentDto`                         | §4.9 path |
//! |------------------------|----------------------------------------|-----------|
//! | Pay directly (default) | `PayDirectly`                          | (c) normal in-month expense — counts once |
//! | Pay from savings       | `PayFromSavings { fund_id }`           | (a) fund DRAW (`is_fund_draw = true`, excluded) |
//! | Spread over N months   | `SpreadOverMonths { fund_id, months }` | (b) buffer-financed -> `repayment_obligation` (D7) |
//!
//! ## Money representation (`BUDGET-MONEY-1`)
//!
//! Every amount on the DTOs is [`budget_domain::Money`] (Decimal-backed, exact).
//! This screen does NO money math; it only formats balances/amounts for display
//! via [`crate::views::ledger::fmt_currency`] (which operates on the exact
//! `Decimal`, no float). No `f64` appears in this module.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use dioxus::prelude::*;

use crate::Route;
use crate::components::{NavBar, WindowControls};
use crate::services::{
    CsvScanResultDto, EnvelopeCategoryDto, FundDto, OpenPendingChargeDto, PendingRowDto,
    RecentlyTriagedDto, TreatmentDto, TriageRequestDto, TriageSuggestionDto,
    delete_ledger_transaction, get_data_source_modes, get_envelope_summary, get_pending_inbox,
    list_funds, list_held_balances, list_open_pending_charges, list_recently_triaged, logout,
    scan_bank_csv_folder, suggest_pending_triage, sync_plaid_vault_accounts, triage_transaction,
    undo_triage_transaction,
};
use crate::views::amazon_email_reviews::AmazonEmailReviews;
use crate::views::csv_import_dialog::{CsvImportDialog, format_upload_summary};
use crate::views::data_source_toggle::{DataSourceSurface, DataSourceToggle};
use crate::views::ledger::fmt_currency;
use crate::views::paste_pending_dialog::{PastePendingDialog, format_paste_pending_summary};
use crate::views::pre_plaid_pending::PrePlaidPending;
use crate::views::split_hold::SplitHoldPanel;

// ---------------------------------------------------------------------------
// Per-row draft state
// ---------------------------------------------------------------------------

/// Which of the three `SPEC §4.9` treatments the user has chosen for a row. The
/// fund id + months live separately in the draft so switching treatment does not
/// lose a partially-filled value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TreatmentChoice {
    /// (c) Pay directly through the budget — the DEFAULT / most common case.
    #[default]
    PayDirectly,
    /// (a) Pay from a savings/surplus fund accrual — a fund draw.
    PayFromSavings,
    /// (b) Spread over the next few months — buffer-financed (D7).
    SpreadOverMonths,
    /// (d) Transfer / card payment — NOT an expense (`SPEC §4.11` D10). Sets
    /// `is_transfer = true`; requires no category and no fund.
    Transfer,
    /// (e) Count as income — a points/cashback redemption or other unplanned inflow
    /// (`SPEC §4.12`). Sets `income_kind = New`; requires no category and no fund.
    CountAsIncome,
    /// (f) Paycheck / budgeted income (`SPEC §4.8`). Sets `income_kind = Budgeted`
    /// so it reconciles against expected income at month rollover without
    /// double-counting; requires no category and no fund.
    BudgetedIncome,
}

impl TreatmentChoice {
    /// Parse the `<select>` value.
    fn from_value(v: &str) -> Self {
        match v {
            "savings" => Self::PayFromSavings,
            "spread" => Self::SpreadOverMonths,
            "transfer" => Self::Transfer,
            "income" => Self::CountAsIncome,
            "paycheck" => Self::BudgetedIncome,
            _ => Self::PayDirectly,
        }
    }

    /// The `<select>` option value for this choice.
    fn as_value(self) -> &'static str {
        match self {
            Self::PayDirectly => "direct",
            Self::PayFromSavings => "savings",
            Self::SpreadOverMonths => "spread",
            Self::Transfer => "transfer",
            Self::CountAsIncome => "income",
            Self::BudgetedIncome => "paycheck",
        }
    }
}

/// The editable draft for one pending row, held in the per-screen draft map keyed
/// by transaction id. All fields start empty/default; submit validates them.
#[derive(Clone, Default)]
struct RowDraft {
    /// Selected category id (empty until the user picks one — required on submit).
    category_id: String,
    /// Free-text comment (optional).
    comment: String,
    /// The chosen treatment.
    treatment: TreatmentChoice,
    /// Selected fund id (used by `PayFromSavings` + `SpreadOverMonths`).
    fund_id: String,
    /// Months for `SpreadOverMonths` (string-held; parsed + validated on submit).
    months: String,
    /// A submit-time error for this row, shown inline (`None` = no error).
    error: Option<String>,
    /// Optional short rationale from Gemini auto-fill (`None` = not auto-filled).
    ai_reason: Option<String>,
    /// `true` while this row's submit is in flight (disables its button).
    submitting: bool,
    /// CSV / Local mode: the open pending charge this closed row settles (empty =
    /// none; the row is a brand-new charge). Pre-filled from the server's
    /// deterministic match or Gemini's, always user-confirmable.
    settles_pending_id: String,
    /// `true` once the user picked (or cleared) the pending charge by hand, so a
    /// later auto-fill never overrides their choice.
    settles_touched: bool,
}

// ---------------------------------------------------------------------------
// The Pending triage screen
// ---------------------------------------------------------------------------

/// The Pending triage inbox + Pull button (`SPEC §7`).
///
/// ### Manual QA notes (what Zach should see + click)
///
/// 1. On load the page fetches the Pending inbox, the user's funds, and the
///    category list (the current month's envelope summary supplies category
///    id+name). All three are `AuthedUser`-gated server calls.
/// 2. **Pull button** (top right): click it -> it calls the Plaid cursor sync,
///    then refetches the inbox. A status line reports `added / modified / removed`
///    and the new inbox size. If bank sync is not configured on the deployment
///    (no Plaid creds / vault) the server returns 503 and the status line says so
///    plainly; the inbox below still works over any existing rows.
/// 3. **Inbox**: one card per pending (settled, uncategorized) transaction showing
///    Date / Amount / Description (read-only). An empty inbox shows "Nothing to
///    triage."
/// 4. **Category** (`<select>`, required): the user's category names. Submitting
///    without a category shows an inline "Pick a category" error.
/// 5. **Comment** (`<input>`, optional): free text stored on `transactions.comment`.
/// 6. **Treatment** (`<select>`): "Pay directly" (default) / "Pay from savings" /
///    "Spread over N months".
///    - Pay directly: no extra fields.
///    - Pay from savings: a fund `<select>` (all funds; balance shown) appears.
///    - Spread over N months: a *buffer-only* fund `<select>` + a months
///      `<input type=number min=1>` appear. Submitting with months < 1 or no fund
///      shows an inline error.
/// 7. **Triage**: click "Triage" on a row -> it calls `triage_transaction`
///    atomically. On success the row disappears from the inbox (it now has a
///    category and is in the ledger). On failure the row shows an inline error and
///    stays.
/// 8. **Nav**: "Back to ledger" returns to the month ledger; "Sign out" ends the
///    session.
/// 9. Money: inspect the network JSON — every amount/balance is an exact decimal
///    string, no float (`BUDGET-MONEY-1`).
///
/// TODO(visual-polish): card spacing, colour-coding amounts, a per-row success
/// toast. Marked for the manual-QA pass.
#[component]
#[must_use]
pub fn PendingView() -> Element {
    // The drafts map: transaction id -> the row's editable state. Persists across
    // re-renders so a partially-filled row keeps its inputs while others submit.
    let drafts = use_signal(HashMap::<String, RowDraft>::new);

    // A monotonically-incrementing refresh token: bumping it re-runs the inbox
    // fetch (after a Pull or a successful triage).
    let mut refresh = use_signal(|| 0_u32);

    // Pull / CSV import status line (None = no import or pull yet).
    let pull_status = use_signal(|| Option::<Result<String, String>>::None);
    let mut show_import_dialog = use_signal(|| false);
    let mut show_paste_pending_dialog = use_signal(|| false);

    // Fetches: inbox (re-runs on refresh), funds, categories.
    let inbox = use_resource(move || {
        let _ = refresh();
        async move { get_pending_inbox().await }
    });
    let mut session_guard = crate::use_session_guard();
    use_effect(move || {
        if let Some(Err(ref e)) = *inbox.read() {
            let _ = session_guard.sign_out_if_unauthorized(e);
        }
    });
    let funds = use_resource(move || async move { list_funds().await });
    // Held-money names already in use (§2.11), suggested when holding a row.
    let held = use_resource(move || {
        let _ = refresh();
        async move { list_held_balances().await }
    });
    // Open pending charges a closed row may settle (empty in Ledger Plaid mode).
    let open_charges = use_resource(move || {
        let _ = refresh();
        async move { list_open_pending_charges().await }
    });
    // Ledger data source (m0015). While loading, assume CSV mode; the server
    // enforces the rule either way.
    let mut modes_refresh = use_signal(|| 0_u32);
    let modes = use_resource(move || {
        let _ = modes_refresh();
        async move { get_data_source_modes().await }
    });
    let categories = use_resource(move || async move {
        let (y, m) = current_ym();
        get_envelope_summary(y, m).await
    });

    let page_nav = use_navigator();
    let on_signout = move |()| {
        spawn(async move {
            let _ = logout().await;
            page_nav.push(Route::Login {});
        });
    };

    // Read-only Key Vault / Secret-Store Plaid sync handler (never creates Link Items).
    let mut pull_status_w = pull_status;
    let on_pull = move |_| {
        spawn(async move {
            pull_status_w.set(Some(Ok(
                "Asking your banks for their latest data, then syncing (up to 30 seconds)…"
                    .to_owned(),
            )));
            match sync_plaid_vault_accounts().await {
                Ok(r) => {
                    let mut summary = format!(
                        "Plaid synced {} item(s): {} new txn(s), {} updated, {} removed, {} cash balance(s), {} investment acct(s) ({} holding(s)).",
                        r.items_processed,
                        r.transactions_imported,
                        r.transactions_updated,
                        r.transactions_removed,
                        r.cash_balances_updated,
                        r.investment_accounts_synced,
                        r.positions_upserted,
                    );
                    if r.transactions_matched_pre_plaid > 0 {
                        let _ = write!(
                            summary,
                            " {} charge(s) entered before the switch to Plaid were matched to their Plaid transactions (counted once, your category kept).",
                            r.transactions_matched_pre_plaid
                        );
                    }
                    if !r.login_required_institutions.is_empty() {
                        let _ = write!(
                            summary,
                            " Re-auth needed (Update Mode, 0 extra Items): {}.",
                            r.login_required_institutions.join(", ")
                        );
                    }
                    if !r.freshness.is_empty() {
                        let _ = write!(summary, " {}.", r.freshness.join(". "));
                    }
                    if !r.warnings.is_empty() {
                        let _ = write!(summary, " Notes: {}", r.warnings.join("; "));
                    }
                    if r.login_required_institutions.is_empty() {
                        pull_status_w.set(Some(Ok(summary)));
                    } else {
                        pull_status_w.set(Some(Err(summary)));
                    }
                    refresh.set(refresh() + 1);
                }
                Err(e) => {
                    pull_status_w.set(Some(Err(format!("Plaid sync unavailable: {e}"))));
                }
            }
        });
    };

    let mut scanning_csv = use_signal(|| false);
    let mut csv_status_w = pull_status;
    let on_scan_csv = move |_| {
        if *scanning_csv.read() {
            return;
        }
        scanning_csv.set(true);
        spawn(async move {
            csv_status_w.set(Some(Ok("Scanning bank CSV folder…".to_owned())));
            match scan_bank_csv_folder().await {
                Ok(r) => {
                    let mut msg = format!(
                        "Scanned {}: {} file(s) -> {} imported, {} duplicate(s) skipped, {} pre-cutover skipped. {} awaiting triage.",
                        r.folder,
                        r.files_processed,
                        r.imported,
                        r.skipped_duplicates,
                        r.skipped_before_cutover,
                        r.pending_inbox_size
                    );
                    if r.errors.is_empty() {
                        csv_status_w.set(Some(Ok(msg)));
                    } else {
                        let _ = write!(msg, " Errors: {}", r.errors.join(" | "));
                        csv_status_w.set(Some(Err(msg)));
                    }
                    refresh.set(refresh() + 1);
                }
                Err(e) => {
                    csv_status_w.set(Some(Err(format!("CSV scan failed: {e}"))));
                }
            }
            scanning_csv.set(false);
        });
    };

    let mut auto_filling = use_signal(|| false);
    let mut ai_status_w = pull_status;
    let mut drafts_ai_w = drafts;
    let on_auto_fill = move |_| {
        if *auto_filling.read() {
            return;
        }
        auto_filling.set(true);
        spawn(async move {
            ai_status_w.set(Some(
                Ok("Auto-filling pending rows with Gemini…".to_owned()),
            ));
            match suggest_pending_triage().await {
                Ok(r) => {
                    if r.total_pending == 0 {
                        ai_status_w.set(Some(Ok(
                            "Inbox is empty — nothing to auto-fill.".to_owned()
                        )));
                    } else {
                        let active_ids: HashSet<String> = match &*inbox.read() {
                            Some(Ok(rows)) => rows.iter().map(|row| row.id.clone()).collect(),
                            _ => HashSet::new(),
                        };
                        let applied = apply_suggestions_to_drafts(
                            &mut drafts_ai_w.write(),
                            &r.suggestions,
                            &active_ids,
                        );
                        ai_status_w.set(Some(Ok(format!(
                            "Auto-filled {applied} of {} pending row(s) with {}. Review and click Triage to confirm.",
                            active_ids.len(),
                            r.model_used
                        ))));
                    }
                }
                Err(e) => {
                    ai_status_w.set(Some(Err(format!("Auto-fill failed: {e}"))));
                }
            }
            auto_filling.set(false);
        });
    };

    let mut triaging_all = use_signal(|| false);
    let mut drafts_all_w = drafts;
    let mut all_status_w = pull_status;
    let on_triage_all = move |_| {
        if *triaging_all.read() || *auto_filling.read() {
            return;
        }
        let rows: Vec<PendingRowDto> = match &*inbox.read() {
            Some(Ok(r)) => r.clone(),
            _ => return,
        };
        if rows.is_empty() {
            return;
        }
        let open_now: Vec<OpenPendingChargeDto> = match &*open_charges.read() {
            Some(Ok(o)) => o.clone(),
            _ => Vec::new(),
        };

        // Validate every row's current draft (or default draft) before submitting.
        let mut ready: Vec<(String, TriageRequestDto)> = Vec::new();
        let mut incomplete: usize = 0;
        {
            let mut map = drafts_all_w.write();
            for row in &rows {
                let draft = map
                    .entry(row.id.clone())
                    .or_insert_with(|| default_draft_for_row(row, &open_now));
                if draft.submitting {
                    continue;
                }
                if let Some((cat_id, treatment, comment)) = validate_draft(draft) {
                    draft.submitting = true;
                    draft.error = None;
                    ready.push((
                        row.id.clone(),
                        TriageRequestDto {
                            transaction_id: row.id.clone(),
                            category_id: cat_id,
                            comment,
                            treatment,
                            settles_pending_id: settles_for_submit(row, draft),
                        },
                    ));
                } else {
                    draft.error =
                        Some("Choose a category (or fund / months) before triaging.".to_owned());
                    incomplete += 1;
                }
            }
        }

        if ready.is_empty() {
            all_status_w.set(Some(Err(format!(
                "{incomplete} row(s) still need a category or fund before triaging."
            ))));
            return;
        }

        triaging_all.set(true);
        let mut refresh_w = refresh;
        spawn(async move {
            let mut succeeded: usize = 0;
            let mut failed: usize = 0;
            for (id, req) in ready {
                match triage_transaction(req).await {
                    Ok(_) => {
                        drafts_all_w.write().remove(&id);
                        succeeded += 1;
                    }
                    Err(e) => {
                        let mut map = drafts_all_w.write();
                        let d = map.entry(id).or_default();
                        d.submitting = false;
                        d.error = Some(format!("Triage failed: {e}"));
                        failed += 1;
                    }
                }
            }
            if succeeded > 0 {
                refresh_w.set(refresh_w() + 1);
            }
            let summary = match (failed, incomplete) {
                (0, 0) => Ok(format!("Triaged all {succeeded} transaction(s).")),
                (0, inc) => Ok(format!(
                    "Triaged {succeeded} transaction(s); {inc} row(s) still need a category or fund."
                )),
                (fail, inc) => Err(format!(
                    "Triaged {succeeded} transaction(s); {fail} failed, {inc} incomplete."
                )),
            };
            all_status_w.set(Some(summary));
            triaging_all.set(false);
        });
    };

    let mut import_status_w = pull_status;
    let on_csv_imported = move |result: CsvScanResultDto| {
        show_import_dialog.set(false);
        import_status_w.set(Some(format_upload_summary(&result)));
        refresh.set(refresh() + 1);
    };

    let inbox_has_rows = matches!(&*inbox.read(), Some(Ok(rows)) if !rows.is_empty());

    // Derive the category + fund option lists once per render.
    let category_opts: Vec<EnvelopeCategoryDto> = match &*categories.read() {
        Some(Ok(s)) => s.categories.clone(),
        _ => vec![],
    };
    let fund_opts: Vec<FundDto> = match &*funds.read() {
        Some(Ok(f)) => f.clone(),
        _ => vec![],
    };
    let open_opts: Vec<OpenPendingChargeDto> = match &*open_charges.read() {
        Some(Ok(o)) => o.clone(),
        _ => vec![],
    };
    let held_labels: Vec<String> = match &*held.read() {
        Some(Ok(h)) => h.iter().map(|b| b.label.clone()).collect(),
        _ => vec![],
    };
    let current_modes = match &*modes.read() {
        Some(Ok(m)) => Some(*m),
        _ => None,
    };
    // CSV / Local mode unless the user switched the Ledger to Plaid.
    let csv_mode = !current_modes.is_some_and(|m| m.ledger_plaid);

    rsx! {
        div { class: "app-shell",
            // Shared nav bar (RUST-DIOXUS-14 — NavBar is the canonical primitive)
            NavBar { on_signout }

            main { class: "page-content",
                WindowControls {}
                h1 { class: "page-title", "Pending triage" }

                DataSourceToggle {
                    surface: DataSourceSurface::Ledger,
                    modes: current_modes,
                    on_changed: move |_| {
                        modes_refresh.set(modes_refresh() + 1);
                        refresh.set(refresh() + 1);
                    },
                }

                // -- Import Bank CSV dialog + Gemini Auto-Fill + secondary Folder/Plaid actions --
                // CSV workarounds show only in CSV / Local mode; Sync Plaid only in
                // Plaid mode (PROC-HIDE-DEAD-END-1; the server enforces both).
                div { class: "pull-bar",
                    if csv_mode {
                        button {
                            r#type: "button",
                            class: "pull-btn",
                            onclick: move |_| show_import_dialog.set(true),
                            "Import Bank CSV"
                        }
                        button {
                            r#type: "button",
                            class: "pull-btn",
                            onclick: move |_| show_paste_pending_dialog.set(true),
                            "Paste Pending"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "pull-btn",
                        disabled: *auto_filling.read() || *triaging_all.read() || !inbox_has_rows,
                        onclick: on_auto_fill,
                        if *auto_filling.read() { "Auto-Filling…" } else { "Auto-Fill with Gemini" }
                    }
                    button {
                        r#type: "button",
                        class: "triage-btn",
                        disabled: *triaging_all.read() || *auto_filling.read() || !inbox_has_rows,
                        onclick: on_triage_all,
                        if *triaging_all.read() { "Triaging All…" } else { "Triage All" }
                    }
                    if csv_mode {
                        button {
                            r#type: "button",
                            class: "btn--ghost",
                            disabled: *scanning_csv.read(),
                            onclick: on_scan_csv,
                            if *scanning_csv.read() { "Scanning…" } else { "Scan Folder" }
                        }
                    } else {
                        button {
                            r#type: "button",
                            class: "btn--ghost",
                            title: "Sync bank transactions, cash balances, and holdings from pre-stored Key Vault Plaid tokens",
                            onclick: on_pull,
                            "Sync Plaid"
                        }
                    }
                    {
                        match &*pull_status.read() {
                            None if csv_mode => rsx! {
                                span { class: "pull-status",
                                    "Click Import Bank CSV to upload bank/card CSV statements (auto-deduplicated). Closed charges are auto-matched to your pending ones below." }
                            },
                            None => rsx! {
                                span { class: "pull-status",
                                    "Click Sync Plaid to pull bank transactions. When a pending charge settles, the settled charge replaces it and keeps your category." }
                            },
                            Some(Ok(msg)) => rsx! {
                                span { class: "pull-status pull-status--ok", role: "status", "{msg}" }
                            },
                            Some(Err(msg)) => rsx! {
                                span { class: "pull-status pull-status--err", role: "alert", "{msg}" }
                            },
                        }
                    }
                }

                CsvImportDialog {
                    open: *show_import_dialog.read(),
                    on_close: move |()| show_import_dialog.set(false),
                    on_imported: on_csv_imported,
                }
                PastePendingDialog {
                    open: *show_paste_pending_dialog.read(),
                    on_close: move |()| show_paste_pending_dialog.set(false),
                    on_imported: move |res| {
                        show_paste_pending_dialog.set(false);
                        let mut st = pull_status;
                        st.set(Some(Ok(format_paste_pending_summary(&res))));
                        refresh.set(refresh() + 1);
                    },
                }

                // -- Plaid mode: charges from before the switch, still waiting --
                if !csv_mode {
                    PrePlaidPending {
                        refresh,
                        on_changed: move |()| refresh.set(refresh() + 1),
                    }
                }

                // -- Forwarded Amazon emails that need a look (any mode) --
                AmazonEmailReviews {
                    refresh,
                    on_changed: move |()| refresh.set(refresh() + 1),
                }

                // -- The inbox --
                {
                    match &*inbox.read() {
                        None => rsx! { p { class: "loading-text", "Loading inbox…" } },
                        Some(Err(e)) if crate::services::is_unauthorized_error(e) => rsx! {
                            p { class: "loading-text", role: "status", "Session expired — signing out…" }
                        },
                        Some(Err(e)) => rsx! {
                            p { class: "text-error", role: "alert", "Error loading inbox: {e}" }
                            Link { to: Route::Login {}, "Return to login" }
                        },
                        Some(Ok(rows)) if rows.is_empty() => rsx! {
                            p { class: "text-muted",
                                "Nothing to triage. Pull to ingest new transactions." }
                        },
                        Some(Ok(rows)) => {
                            let suggested_claims = suggested_pending_claims(rows, &open_opts);
                            rsx! {
                                div { class: "inbox",
                                    for row in rows.iter() {
                                        PendingRowCard {
                                            key: "{row.id}",
                                            row: row.clone(),
                                            categories: category_opts.clone(),
                                            funds: fund_opts.clone(),
                                            open_charges: open_opts.clone(),
                                            suggested_claims: suggested_claims.clone(),
                                            held_labels: held_labels.clone(),
                                            csv_mode,
                                            drafts,
                                            refresh,
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // -- Recently triaged (collapsible history with Undo) --
                RecentlyTriagedSection {
                    refresh,
                    on_changed: move |()| refresh.set(refresh() + 1),
                }
            }
        }
    }
}

#[component]
fn RecentlyTriagedSection(refresh: Signal<u32>, on_changed: EventHandler<()>) -> Element {
    let mut open = use_signal(|| false);
    let mut busy_id = use_signal(|| Option::<String>::None);
    let mut error = use_signal(|| Option::<String>::None);
    let rows = use_resource(move || {
        let _ = refresh();
        async move { list_recently_triaged().await }
    });

    let list: Vec<RecentlyTriagedDto> = match &*rows.read() {
        Some(Ok(items)) if !items.is_empty() => items.clone(),
        _ => return rsx! {},
    };
    let count = list.len();
    let is_open = open();

    rsx! {
        section { class: "pre-plaid", style: "margin-top: 1.5rem;", aria_label: "Recently triaged",
            div { style: "display: flex; align-items: center; gap: 0.75rem;",
                h2 { class: "pre-plaid__title", style: "margin: 0;", "Recently triaged ({count})" }
                button {
                    r#type: "button",
                    class: "btn--ghost",
                    onclick: move |_| open.set(!is_open),
                    if is_open { "Hide" } else { "Show" }
                }
            }
            if is_open {
                p { class: "text-muted", style: "margin: 0.4rem 0 0.75rem;",
                    "This month's triaged transactions. Click Undo to send a row back to the triage inbox above."
                }
                if let Some(msg) = error() {
                    p { class: "text-error", role: "alert", "{msg}" }
                }
                div { class: "inbox",
                    for row in list {
                        div { class: "inbox-card", key: "{row.id}",
                            div { class: "inbox-card__header",
                                span { class: "inbox-card__date", "{row.date}" }
                                span { class: "inbox-card__amount", "{fmt_currency(row.amount)}" }
                                if row.status == "pending" {
                                    span { class: "badge-mini badge--pending", "Pending" }
                                }
                                span { class: "inbox-card__desc", "{row.description}" }
                                span { class: "badge-mini", "{row.treatment_label}" }
                                if row.can_undo {
                                    button {
                                        r#type: "button",
                                        class: "btn--ghost pre-plaid__remove",
                                        title: "Send this row back to the triage inbox",
                                        disabled: busy_id().as_deref() == Some(row.id.as_str()),
                                        onclick: {
                                            let id = row.id.clone();
                                            move |_| {
                                                let id = id.clone();
                                                busy_id.set(Some(id.clone()));
                                                spawn(async move {
                                                    match undo_triage_transaction(id).await {
                                                        Ok(()) => {
                                                            error.set(None);
                                                            on_changed.call(());
                                                        }
                                                        Err(e) => error.set(Some(format!("Could not undo: {e}"))),
                                                    }
                                                    busy_id.set(None);
                                                });
                                            }
                                        },
                                        "Undo"
                                    }
                                }
                            }
                            if let Some(c) = row.comment.as_deref().filter(|s| !s.trim().is_empty()) {
                                p { class: "text-muted", style: "margin: 0.25rem 0 0;", "{c}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// One pending-row triage card
// ---------------------------------------------------------------------------

#[component]
fn PendingRowCard(
    row: PendingRowDto,
    categories: Vec<EnvelopeCategoryDto>,
    funds: Vec<FundDto>,
    /// Open pending charges this row may settle (CSV / Local mode only).
    open_charges: Vec<OpenPendingChargeDto>,
    /// Server-suggested settlement per closed row (row id -> pending id). Rows the
    /// user has not touched have no draft yet, so their suggestion still claims
    /// the charge and must be hidden from every other row's picker.
    suggested_claims: HashMap<String, String>,
    /// Held-money names already in use, suggested by "Split or hold" (§2.11).
    held_labels: Vec<String>,
    /// `true` in CSV / Local mode: show the pending-charge picker and Delete.
    csv_mode: bool,
    /// The shared draft map (keyed by transaction id).
    drafts: Signal<HashMap<String, RowDraft>>,
    /// The inbox refresh token; bumped after a successful triage so the row drops
    /// out of the refetched inbox.
    refresh: Signal<u32>,
) -> Element {
    let txn_id = row.id.clone();
    // "Split or hold" (§2.11) is offered on posted rows; parts open it to Undo.
    let mut show_split_hold = use_signal(|| false);
    let can_split_or_hold = !row.is_pending;

    // Pull this row's current draft (default if not yet touched). SPEC §4.11 D10 /
    // §4.12: when Plaid's category suggests a transfer or income AND the user has not
    // yet touched this row, PRE-SELECT that treatment for them to confirm. Transfer
    // takes precedence if both somehow matched (the safer default — it excludes rather
    // than adds to income). This is a UI suggestion only — the server never auto-sets
    // is_transfer / income_kind; the user confirms (or switches) and the actual
    // mutation happens on Triage.
    let default_draft = default_draft_for_row(&row, &open_charges);
    let draft = drafts
        .read()
        .get(&txn_id)
        .cloned()
        .unwrap_or_else(|| default_draft.clone());
    let treatment = draft.treatment;

    // -- Input handlers (each mutates this row's draft entry in place) --
    let mut drafts_w = drafts;
    let id_cat = txn_id.clone();
    let def_cat = default_draft.clone();
    let on_category = move |e: FormEvent| {
        let mut map = drafts_w.write();
        let entry = map.entry(id_cat.clone()).or_insert_with(|| def_cat.clone());
        entry.category_id = e.value();
        entry.ai_reason = None;
    };
    let id_com = txn_id.clone();
    let def_com = default_draft.clone();
    let on_comment = move |e: FormEvent| {
        let mut map = drafts_w.write();
        map.entry(id_com.clone())
            .or_insert_with(|| def_com.clone())
            .comment = e.value();
    };
    let id_treat = txn_id.clone();
    let def_treat = default_draft.clone();
    let on_treatment = move |e: FormEvent| {
        let mut map = drafts_w.write();
        let entry = map
            .entry(id_treat.clone())
            .or_insert_with(|| def_treat.clone());
        entry.treatment = TreatmentChoice::from_value(&e.value());
        entry.ai_reason = None;
    };
    let id_fund = txn_id.clone();
    let def_fund = default_draft.clone();
    let on_fund = move |e: FormEvent| {
        let mut map = drafts_w.write();
        map.entry(id_fund.clone())
            .or_insert_with(|| def_fund.clone())
            .fund_id = e.value();
    };
    let id_months = txn_id.clone();
    let def_months = default_draft.clone();
    let on_months = move |e: FormEvent| {
        let mut map = drafts_w.write();
        map.entry(id_months.clone())
            .or_insert_with(|| def_months.clone())
            .months = e.value();
    };

    // -- Pending-charge picker (CSV / Local mode, closed rows only) --
    let mut match_query = use_signal(String::new);
    let id_settle = txn_id.clone();
    let def_settle = default_draft.clone();
    let open_for_settle = open_charges.clone();
    let on_settles = move |e: FormEvent| {
        let mut map = drafts_w.write();
        let entry = map
            .entry(id_settle.clone())
            .or_insert_with(|| def_settle.clone());
        apply_pending_choice(entry, &e.value(), &open_for_settle);
    };
    let show_picker = csv_mode && !row.is_pending && !open_charges.is_empty();
    let claimed_elsewhere = claimed_by_other_rows(&txn_id, &drafts.read(), &suggested_claims);
    let picker_options = if show_picker {
        filter_pending_candidates(
            &row,
            &open_charges,
            &match_query.read(),
            &draft.settles_pending_id,
            &claimed_elsewhere,
        )
    } else {
        Vec::new()
    };
    let auto_matched = !draft.settles_touched && !draft.settles_pending_id.is_empty();

    // -- Submit: validate the draft -> map to TreatmentDto -> triage_transaction --
    let id_submit = txn_id.clone();
    let def_submit = default_draft;
    let row_submit = row.clone();
    let mut refresh_w = refresh;
    let on_submit = move |_| {
        let id = id_submit.clone();
        let fallback_draft = def_submit.clone();
        let row_submit = row_submit.clone();
        spawn(async move {
            // Read + validate the current draft (preserving pre-selected Transfer
            // / CountAsIncome defaults even if the user clicked Triage directly).
            let current = drafts_w
                .read()
                .get(&id)
                .cloned()
                .unwrap_or_else(|| fallback_draft.clone());
            if current.submitting {
                return;
            }
            let Some((category_id, treatment_dto, comment)) = validate_draft(&current) else {
                // validate_draft set the error already.
                let mut map = drafts_w.write();
                let d = map
                    .entry(id.clone())
                    .or_insert_with(|| fallback_draft.clone());
                if d.error.is_none() {
                    d.error = Some("Please complete the row.".to_owned());
                }
                return;
            };

            // Mark in flight + clear any prior error.
            {
                let mut map = drafts_w.write();
                let d = map
                    .entry(id.clone())
                    .or_insert_with(|| fallback_draft.clone());
                d.submitting = true;
                d.error = None;
            }

            let req = TriageRequestDto {
                transaction_id: id.clone(),
                category_id,
                comment,
                treatment: treatment_dto,
                settles_pending_id: settles_for_submit(&row_submit, &current),
            };
            match triage_transaction(req).await {
                Ok(_) => {
                    // Drop the draft and refresh the inbox (the row leaves it).
                    drafts_w.write().remove(&id);
                    refresh_w.set(refresh_w() + 1);
                }
                Err(e) => {
                    let mut map = drafts_w.write();
                    let d = map.entry(id.clone()).or_default();
                    d.submitting = false;
                    d.error = Some(format!("Triage failed: {e}"));
                }
            }
        });
    };

    let id_for_delete = row.id.clone();
    let on_delete = move |_| {
        let id = id_for_delete.clone();
        {
            let mut map = drafts.write();
            let d = map.entry(id.clone()).or_default();
            if d.submitting {
                return;
            }
            d.submitting = true;
            d.error = None;
        }
        let mut drafts_w = drafts;
        let mut refresh_w = refresh;
        spawn(async move {
            match delete_ledger_transaction(id.clone()).await {
                Ok(()) => {
                    drafts_w.write().remove(&id);
                    refresh_w.set(refresh_w() + 1);
                }
                Err(e) => {
                    let mut map = drafts_w.write();
                    let d = map.entry(id.clone()).or_default();
                    d.submitting = false;
                    d.error = Some(format!("Delete failed: {e}"));
                }
            }
        });
    };

    // The amount on a pending row is an expense (negative). Apply the negative-amount
    // class so it is visually distinct (red).
    let amount_class = if row.amount.is_negative() {
        "inbox-card__amount amount--negative"
    } else {
        "inbox-card__amount"
    };

    rsx! {
        div { class: "inbox-card",
            // -- Read-only header: date / amount / pending badge / account / description --
            div { class: "inbox-card__header",
                span { class: "inbox-card__date", "{row.date}" }
                span { class: "{amount_class}", "{fmt_currency(row.amount)}" }
                if row.is_pending {
                    span { class: "badge--pending", "Pending" }
                }
                if row.is_split_part {
                    span { class: "badge--account", "Split part" }
                }
                if let Some(acct) = &row.account_label {
                    span { class: "badge--account", "{acct}" }
                } else {
                    span {
                        class: "badge--warn-account",
                        title: "No bank/last-4 detected on this row; include bank name or last-4 in uploaded CSV filename/header when possible.",
                        "No account linked"
                    }
                }
                span { class: "inbox-card__desc", "{row.description}" }
            }

            // -- Editable controls --
            div { class: "inbox-card__fields",

                // Category — required for the expense treatments, hidden for Transfer
                // (SPEC §4.11 D10) and CountAsIncome (SPEC §4.12), neither of which
                // carries a category; hiding the dead-end affordance per
                // PROC-HIDE-DEAD-END-1.
                if !matches!(
                    treatment,
                    TreatmentChoice::Transfer
                        | TreatmentChoice::CountAsIncome
                        | TreatmentChoice::BudgetedIncome
                ) {
                    label { class: "field-label",
                        "Category"
                        select {
                            style: "min-width: 150px;",
                            value: "{draft.category_id}",
                            onchange: on_category,
                            option { value: "", selected: draft.category_id.is_empty(), "— choose —" }
                            for cat in categories.iter() {
                                option {
                                    key: "{cat.id}",
                                    value: "{cat.id}",
                                    selected: draft.category_id == cat.id,
                                    "{cat.name}"
                                }
                            }
                        }
                    }
                }

                // Comment (optional).
                label { class: "field-label",
                    "Comment"
                    input {
                        style: "min-width: 180px;",
                        r#type: "text",
                        value: "{draft.comment}",
                        oninput: on_comment,
                        placeholder: "optional note",
                    }
                }

                // Treatment.
                label { class: "field-label",
                    "Treatment"
                    select {
                        style: "min-width: 170px;",
                        value: "{treatment.as_value()}",
                        onchange: on_treatment,
                        option { value: "direct", selected: treatment == TreatmentChoice::PayDirectly, "Pay directly (default)" }
                        option { value: "savings", selected: treatment == TreatmentChoice::PayFromSavings, "Pay from savings" }
                        option { value: "spread", selected: treatment == TreatmentChoice::SpreadOverMonths, "Spread over months" }
                        option { value: "transfer", selected: treatment == TreatmentChoice::Transfer, "Transfer / card payment (not an expense)" }
                        option { value: "paycheck", selected: treatment == TreatmentChoice::BudgetedIncome, "Paycheck (budgeted income)" }
                        option { value: "income", selected: treatment == TreatmentChoice::CountAsIncome, "Count as income (points / cashback)" }
                    }
                    // SPEC §4.11 D10 / BUDGET-TRANSFER-EXCLUDE-1: show a hint when
                    // Plaid's category indicates a card payment or account transfer. The
                    // hint appears only when the treatment is currently Transfer AND the
                    // row carries a server-computed suggestion — it confirms WHY this
                    // treatment is pre-selected without forcing the user to accept it.
                    // Never auto-submitted; the user still clicks "Triage" to confirm.
                    if treatment == TreatmentChoice::Transfer && row.suggested_transfer {
                        span { class: "transfer-hint",
                            "Plaid: looks like a card payment" }
                    }
                    // SPEC §4.12 / BUDGET-POINTS-INCOME-1: parallel hint for the income
                    // suggestion (points / cashback redemption). Suggestion only; the user
                    // still clicks "Triage" to confirm.
                    if treatment == TreatmentChoice::CountAsIncome && row.suggested_income {
                        span { class: "transfer-hint",
                            "Plaid: looks like points / cashback income" }
                    }
                    if let Some(reason) = &draft.ai_reason {
                        span { class: "transfer-hint",
                            "Gemini: {reason}" }
                    }
                }

                // Treatment-specific sub-fields.
                if treatment == TreatmentChoice::PayFromSavings {
                    label { class: "field-label",
                        "Fund"
                        select {
                            style: "min-width: 170px;",
                            value: "{draft.fund_id}",
                            onchange: on_fund.clone(),
                            option { value: "", selected: draft.fund_id.is_empty(), "— choose fund —" }
                            for f in funds.iter() {
                                option {
                                    key: "{f.id}",
                                    value: "{f.id}",
                                    selected: draft.fund_id == f.id,
                                    "{f.name} ({f.kind}, {fmt_currency(f.balance)})"
                                }
                            }
                        }
                    }
                }
                if treatment == TreatmentChoice::SpreadOverMonths {
                    label { class: "field-label",
                        "Buffer fund"
                        select {
                            style: "min-width: 170px;",
                            value: "{draft.fund_id}",
                            onchange: on_fund,
                            option { value: "", selected: draft.fund_id.is_empty(), "— choose buffer —" }
                            // Only buffer funds are valid for buffer-financing (D7);
                            // the server re-validates, but we hide the dead-end choice.
                            for f in funds.iter().filter(|f| f.is_buffer) {
                                option {
                                    key: "{f.id}",
                                    value: "{f.id}",
                                    selected: draft.fund_id == f.id,
                                    "{f.name} ({fmt_currency(f.balance)})"
                                }
                            }
                        }
                    }
                    label { class: "field-label",
                        "Months"
                        input {
                            style: "width: 80px;",
                            r#type: "number",
                            min: "1",
                            value: "{draft.months}",
                            oninput: on_months,
                            placeholder: "e.g. 3",
                        }
                    }
                }

                // Submit & Delete (Delete is a CSV / Local-mode workaround).
                // Pending inflows cannot be triaged until they post (income never
                // counts until settled, and split/hold requires a posted row).
                if row.is_pending && row.amount.is_positive() {
                    span { class: "text-muted",
                        "Waiting to post — deposits can be triaged or split once settled."
                    }
                } else {
                    button {
                        class: "triage-btn",
                        disabled: draft.submitting,
                        onclick: on_submit,
                        if draft.submitting { "Triaging…" } else { "Triage" }
                    }
                }
                if csv_mode && !row.is_split_part {
                    button {
                        r#type: "button",
                        class: "btn--ghost",
                        disabled: draft.submitting,
                        onclick: on_delete,
                        "Delete"
                    }
                }
                if can_split_or_hold {
                    button {
                        r#type: "button",
                        class: "btn--ghost",
                        aria_expanded: "{show_split_hold}",
                        onclick: move |_| show_split_hold.set(!show_split_hold()),
                        if row.is_split_part { "Hold or undo split…" } else { "Split or hold…" }
                    }
                }

                // BUDGET-NO-DOUBLE-CHARGE-1: which already-recorded pending charge
                // this closed charge settles. Triage removes (or links) it in the
                // same unit of work so the purchase counts exactly once.
                if show_picker {
                    div { class: "pending-match",
                        label { class: "field-label",
                            "Find pending charge"
                            input {
                                style: "min-width: 200px;",
                                r#type: "search",
                                value: "{match_query}",
                                placeholder: "merchant, amount, or date",
                                oninput: move |e: FormEvent| match_query.set(e.value()),
                            }
                        }
                        label { class: "field-label",
                            "Settles pending charge"
                            select {
                                style: "min-width: 280px;",
                                value: "{draft.settles_pending_id}",
                                onchange: on_settles,
                                option {
                                    value: "",
                                    selected: draft.settles_pending_id.is_empty(),
                                    "— none (new charge) —"
                                }
                                for c in picker_options.iter() {
                                    option {
                                        key: "{c.id}",
                                        value: "{c.id}",
                                        selected: draft.settles_pending_id == c.id,
                                        "{pending_option_label(c)}"
                                    }
                                }
                            }
                        }
                        if auto_matched {
                            span { class: "pending-match__hint",
                                "Auto-matched — the pending charge is removed when you Triage. Pick “none” if this is a new charge." }
                        }
                    }
                }
            }

            // -- Split or hold (§2.11) --
            if can_split_or_hold && show_split_hold() {
                SplitHoldPanel {
                    row_id: txn_id.clone(),
                    amount: row.amount,
                    is_split_part: row.is_split_part,
                    held_labels,
                    on_done: move |()| {
                        show_split_hold.set(false);
                        refresh_w.set(refresh_w() + 1);
                    },
                }
            }

            // -- Inline error --
            if let Some(err) = &draft.error {
                p { class: "inline-error", role: "alert", "{err}" }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Validation: draft -> (category_id, TreatmentDto, comment) or set the error
// ---------------------------------------------------------------------------

/// Validate a row draft and, on success, return the pieces of the triage request.
///
/// On failure it returns `None` and writes the inline `error` is the CALLER's job
/// (this is a pure function of the draft); the caller reads the returned `None` and
/// surfaces the message it already set, OR a generic fallback. We keep validation
/// pure (no `Signal` access) so it is trivially testable.
///
/// Rules (`SPEC §4.9` / `§4.11` / the BACKEND-3 contract):
///   - category is required for the three EXPENSE treatments (it is what removes the
///     row from the inbox), and NOT required for `Transfer` (which removes the row
///     via `is_transfer = true`, `SPEC §4.11` D10);
///   - `PayFromSavings` needs a fund;
///   - `SpreadOverMonths` needs a (buffer) fund AND `months >= 1`;
///   - `PayDirectly` needs nothing extra;
///   - `Transfer` needs nothing extra (no category, no fund).
///
/// The empty-string comment normalizes to `None` (no note), non-empty to `Some`. The
/// returned category is `Some(id)` for an expense treatment and `None` for `Transfer`.
fn validate_draft(draft: &RowDraft) -> Option<(Option<String>, TreatmentDto, Option<String>)> {
    let comment = if draft.comment.trim().is_empty() {
        None
    } else {
        Some(draft.comment.clone())
    };
    let treatment = match draft.treatment {
        TreatmentChoice::PayDirectly => TreatmentDto::PayDirectly,
        TreatmentChoice::PayFromSavings => {
            if draft.fund_id.is_empty() {
                return None;
            }
            TreatmentDto::PayFromSavings {
                fund_id: draft.fund_id.clone(),
            }
        }
        TreatmentChoice::SpreadOverMonths => {
            if draft.fund_id.is_empty() {
                return None;
            }
            let months: i32 = draft.months.trim().parse().ok()?;
            if months < 1 {
                return None;
            }
            TreatmentDto::SpreadOverMonths {
                fund_id: draft.fund_id.clone(),
                months,
            }
        }
        // SPEC §4.11 D10: Transfer requires neither a category nor a fund.
        TreatmentChoice::Transfer => TreatmentDto::Transfer,
        // SPEC §4.12: CountAsIncome requires neither a category nor a fund.
        TreatmentChoice::CountAsIncome => TreatmentDto::CountAsIncome,
        // SPEC §4.8: BudgetedIncome requires neither a category nor a fund.
        TreatmentChoice::BudgetedIncome => TreatmentDto::BudgetedIncome,
    };
    // Category is required for the expense treatments only; Transfer and income
    // treatments carry none.
    let category_id = if matches!(
        treatment,
        TreatmentDto::Transfer | TreatmentDto::CountAsIncome | TreatmentDto::BudgetedIncome
    ) {
        None
    } else {
        if draft.category_id.is_empty() {
            return None;
        }
        Some(draft.category_id.clone())
    };
    Some((category_id, treatment, comment))
}

/// Compute the initial draft for an untouched pending row, honoring server-side
/// transfer and cashback/points income hints and, for a closed row, the server's
/// suggested pending-charge match (whose category / note fill the gaps).
fn default_draft_for_row(row: &PendingRowDto, open_charges: &[OpenPendingChargeDto]) -> RowDraft {
    let mut draft = RowDraft {
        treatment: if row.suggested_transfer {
            TreatmentChoice::Transfer
        } else if row.suggested_income {
            TreatmentChoice::CountAsIncome
        } else {
            TreatmentChoice::PayDirectly
        },
        ..Default::default()
    };
    if !row.is_pending
        && let Some(match_id) = &row.suggested_pending_match_id
        && open_charges.iter().any(|c| &c.id == match_id)
    {
        apply_pending_choice(&mut draft, match_id, open_charges);
        // A server suggestion is not a user choice: a later auto-fill may refine it.
        draft.settles_touched = false;
    }
    draft
}

/// Record the user's (or a suggestion's) pending-charge choice on a draft and copy
/// that charge's category and note into the draft where the draft has none yet.
fn apply_pending_choice(draft: &mut RowDraft, choice: &str, open_charges: &[OpenPendingChargeDto]) {
    choice.clone_into(&mut draft.settles_pending_id);
    draft.settles_touched = true;
    draft.error = None;
    let Some(charge) = open_charges.iter().find(|c| c.id == choice) else {
        return;
    };
    if draft.category_id.is_empty()
        && let Some(cat) = &charge.category_id
        && matches!(
            draft.treatment,
            TreatmentChoice::PayDirectly
                | TreatmentChoice::PayFromSavings
                | TreatmentChoice::SpreadOverMonths
        )
    {
        draft.category_id.clone_from(cat);
    }
    if draft.comment.trim().is_empty()
        && let Some(note) = &charge.comment
    {
        draft.comment.clone_from(note);
    }
}

/// The `settles_pending_id` to send for a row: only closed rows settle anything,
/// and an empty choice means "new charge".
fn settles_for_submit(row: &PendingRowDto, draft: &RowDraft) -> Option<String> {
    if row.is_pending || draft.settles_pending_id.trim().is_empty() {
        None
    } else {
        Some(draft.settles_pending_id.clone())
    }
}

/// Picker options for one closed row: open charges matching the search text (by
/// merchant, amount, or date), excluding the row itself and charges another row
/// already claims, closest amount first. The current selection is always kept.
/// Row id -> server-suggested pending charge id, for closed rows whose suggestion
/// is still an open charge. Mirrors the pre-selection in [`default_draft_for_row`].
fn suggested_pending_claims(
    rows: &[PendingRowDto],
    open_charges: &[OpenPendingChargeDto],
) -> HashMap<String, String> {
    rows.iter()
        .filter(|r| !r.is_pending)
        .filter_map(|r| {
            r.suggested_pending_match_id
                .as_ref()
                .filter(|m| open_charges.iter().any(|c| &c.id == *m))
                .map(|m| (r.id.clone(), m.clone()))
        })
        .collect()
}

/// Pending charges already claimed by a row other than `txn_id`: an explicit draft
/// choice wins; a row with no draft yet still claims its server suggestion.
fn claimed_by_other_rows(
    txn_id: &str,
    drafts: &HashMap<String, RowDraft>,
    suggested_claims: &HashMap<String, String>,
) -> HashSet<String> {
    let from_drafts = drafts
        .iter()
        .filter(|(id, _)| id.as_str() != txn_id)
        .map(|(_, d)| d.settles_pending_id.clone())
        .filter(|s| !s.is_empty());
    let from_suggestions = suggested_claims
        .iter()
        .filter(|(id, _)| id.as_str() != txn_id && !drafts.contains_key(id.as_str()))
        .map(|(_, pending_id)| pending_id.clone());
    from_drafts.chain(from_suggestions).collect()
}

fn filter_pending_candidates(
    row: &PendingRowDto,
    open_charges: &[OpenPendingChargeDto],
    query: &str,
    selected: &str,
    claimed_elsewhere: &HashSet<String>,
) -> Vec<OpenPendingChargeDto> {
    let needle = query.trim().to_lowercase();
    let mut out: Vec<OpenPendingChargeDto> = open_charges
        .iter()
        .filter(|c| c.id != row.id)
        .filter(|c| c.id == selected || !claimed_elsewhere.contains(&c.id))
        .filter(|c| {
            c.id == selected
                || needle.is_empty()
                || c.description.to_lowercase().contains(&needle)
                || c.date.contains(&needle)
                || c.amount
                    .abs()
                    .to_string()
                    .contains(needle.trim_start_matches(['$', '-']))
        })
        .cloned()
        .collect();
    out.sort_by_key(|c| {
        (
            (c.amount.abs() - row.amount.abs()).abs().as_decimal(),
            c.date.clone(),
        )
    });
    out
}

/// One picker option label: date · amount · merchant (status).
fn pending_option_label(c: &OpenPendingChargeDto) -> String {
    let desc: String = c.description.chars().take(48).collect();
    format!(
        "{} · {} · {} ({})",
        c.date,
        fmt_currency(c.amount),
        desc,
        c.status
    )
}

/// Apply Gemini (or mock heuristic) triage suggestions into the local `drafts`
/// map without auto-submitting. Only applies to currently-active inbox rows,
/// preserves any comment the user has already typed, never clears a user-chosen
/// category when the AI had no category match, and skips rows mid-submit.
fn apply_suggestions_to_drafts(
    drafts: &mut HashMap<String, RowDraft>,
    suggestions: &[TriageSuggestionDto],
    active_ids: &HashSet<String>,
) -> usize {
    let mut applied = 0;
    for s in suggestions {
        if !active_ids.contains(&s.transaction_id) {
            continue;
        }
        let entry = drafts.entry(s.transaction_id.clone()).or_default();
        if entry.submitting {
            continue;
        }
        if let Some(cat_id) = &s.category_id {
            entry.category_id.clone_from(cat_id);
        }
        match &s.treatment {
            TreatmentDto::PayDirectly => {
                entry.treatment = TreatmentChoice::PayDirectly;
                entry.fund_id.clear();
                entry.months.clear();
            }
            TreatmentDto::PayFromSavings { fund_id } => {
                entry.treatment = TreatmentChoice::PayFromSavings;
                entry.fund_id.clone_from(fund_id);
                entry.months.clear();
            }
            TreatmentDto::SpreadOverMonths { fund_id, months } => {
                entry.treatment = TreatmentChoice::SpreadOverMonths;
                entry.fund_id.clone_from(fund_id);
                entry.months = months.to_string();
            }
            TreatmentDto::Transfer => {
                entry.treatment = TreatmentChoice::Transfer;
                entry.category_id.clear();
                entry.fund_id.clear();
                entry.months.clear();
            }
            TreatmentDto::CountAsIncome => {
                entry.treatment = TreatmentChoice::CountAsIncome;
                entry.category_id.clear();
                entry.fund_id.clear();
                entry.months.clear();
            }
            TreatmentDto::BudgetedIncome => {
                entry.treatment = TreatmentChoice::BudgetedIncome;
                entry.category_id.clear();
                entry.fund_id.clear();
                entry.months.clear();
            }
        }
        if entry.comment.trim().is_empty()
            && let Some(comment) = &s.comment
        {
            entry.comment.clone_from(comment);
        }
        if !entry.settles_touched
            && let Some(match_id) = &s.matched_pending_id
        {
            entry.settles_pending_id.clone_from(match_id);
        }
        entry.ai_reason.clone_from(&s.reason);
        entry.error = None;
        applied += 1;
    }
    applied
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Current year + month (home zone is not load-bearing here — the category list is
/// budget-version scoped, and the active version is the same across the current
/// month regardless of a one-day zone skew). Display-only, no money math.
fn current_ym() -> (i32, i32) {
    use chrono::{Datelike, Utc};
    let now = Utc::now();
    let month = i32::try_from(now.month()).unwrap_or(1);
    (now.year(), month)
}

// ---------------------------------------------------------------------------
// Tests — the pure validation core (no Signal / DB plumbing)
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    // Tests assert on resolved values; `expect` on a known-valid draft is the
    // established test pattern in this crate (see `services::ledger` tests).
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use std::collections::{HashMap, HashSet};

    use super::{
        OpenPendingChargeDto, PendingRowDto, RowDraft, TreatmentChoice, TreatmentDto,
        TriageSuggestionDto, apply_pending_choice, apply_suggestions_to_drafts,
        claimed_by_other_rows, default_draft_for_row, filter_pending_candidates,
        settles_for_submit, validate_draft,
    };

    #[test]
    fn category_is_required() {
        let d = RowDraft::default();
        assert!(validate_draft(&d).is_none(), "no category -> invalid");
    }

    #[test]
    fn pay_directly_needs_only_a_category() {
        let d = RowDraft {
            category_id: "cat-1".to_owned(),
            ..Default::default()
        };
        let (cat, treatment, comment) = validate_draft(&d).expect("valid");
        assert_eq!(cat.as_deref(), Some("cat-1"));
        assert_eq!(treatment, TreatmentDto::PayDirectly);
        assert_eq!(comment, None);
    }

    #[test]
    fn transfer_needs_no_category_or_fund() {
        // SPEC §4.11 D10: the Transfer treatment validates with NO category and NO
        // fund — it removes the row via is_transfer=true, not a category. The
        // returned category is None.
        let d = RowDraft {
            treatment: TreatmentChoice::Transfer,
            ..Default::default()
        };
        let (cat, treatment, _) = validate_draft(&d).expect("transfer with no category is valid");
        assert_eq!(cat, None, "Transfer carries no category");
        assert_eq!(treatment, TreatmentDto::Transfer);
    }

    #[test]
    fn count_as_income_needs_no_category_or_fund() {
        // SPEC §4.12: the CountAsIncome treatment validates with NO category and NO
        // fund — it removes the row via income_kind=New, not a category.
        let d = RowDraft {
            treatment: TreatmentChoice::CountAsIncome,
            ..Default::default()
        };
        let (cat, treatment, _) = validate_draft(&d).expect("income with no category is valid");
        assert_eq!(cat, None, "CountAsIncome carries no category");
        assert_eq!(treatment, TreatmentDto::CountAsIncome);
    }

    #[test]
    fn budgeted_income_needs_no_category_or_fund_and_round_trips() {
        assert_eq!(
            TreatmentChoice::from_value("paycheck"),
            TreatmentChoice::BudgetedIncome
        );
        assert_eq!(TreatmentChoice::BudgetedIncome.as_value(), "paycheck");

        let d = RowDraft {
            treatment: TreatmentChoice::BudgetedIncome,
            ..Default::default()
        };
        let (cat, treatment, _) =
            validate_draft(&d).expect("budgeted income with no category is valid");
        assert_eq!(cat, None);
        assert_eq!(treatment, TreatmentDto::BudgetedIncome);
    }

    #[test]
    fn treatment_choice_income_round_trips_through_select_value() {
        // The <select> value "income" parses back to CountAsIncome and renders back to
        // "income" (guards the option value wiring).
        assert_eq!(
            TreatmentChoice::from_value("income"),
            TreatmentChoice::CountAsIncome
        );
        assert_eq!(TreatmentChoice::CountAsIncome.as_value(), "income");
    }

    #[test]
    fn comment_normalizes_blank_to_none() {
        let d = RowDraft {
            category_id: "cat-1".to_owned(),
            comment: "   ".to_owned(),
            ..Default::default()
        };
        let (_, _, comment) = validate_draft(&d).expect("valid");
        assert_eq!(comment, None);
        let d2 = RowDraft {
            category_id: "cat-1".to_owned(),
            comment: "groceries run".to_owned(),
            ..Default::default()
        };
        let (_, _, comment2) = validate_draft(&d2).expect("valid");
        assert_eq!(comment2.as_deref(), Some("groceries run"));
    }

    #[test]
    fn pay_from_savings_requires_a_fund() {
        let no_fund = RowDraft {
            category_id: "cat-1".to_owned(),
            treatment: TreatmentChoice::PayFromSavings,
            ..Default::default()
        };
        assert!(validate_draft(&no_fund).is_none());

        let ok = RowDraft {
            category_id: "cat-1".to_owned(),
            treatment: TreatmentChoice::PayFromSavings,
            fund_id: "fund-1".to_owned(),
            ..Default::default()
        };
        let (_, treatment, _) = validate_draft(&ok).expect("valid");
        assert_eq!(
            treatment,
            TreatmentDto::PayFromSavings {
                fund_id: "fund-1".to_owned()
            }
        );
    }

    #[test]
    fn spread_requires_fund_and_positive_months() {
        let base = RowDraft {
            category_id: "cat-1".to_owned(),
            treatment: TreatmentChoice::SpreadOverMonths,
            fund_id: "buf-1".to_owned(),
            ..Default::default()
        };

        // Missing months.
        assert!(validate_draft(&base).is_none(), "no months -> invalid");

        // Zero months.
        let zero = RowDraft {
            months: "0".to_owned(),
            ..base.clone()
        };
        assert!(validate_draft(&zero).is_none(), "months < 1 -> invalid");

        // Non-numeric months.
        let junk = RowDraft {
            months: "soon".to_owned(),
            ..base.clone()
        };
        assert!(validate_draft(&junk).is_none(), "non-numeric -> invalid");

        // No fund.
        let no_fund = RowDraft {
            fund_id: String::new(),
            months: "3".to_owned(),
            ..base.clone()
        };
        assert!(validate_draft(&no_fund).is_none(), "no fund -> invalid");

        // Valid.
        let ok = RowDraft {
            months: "3".to_owned(),
            ..base
        };
        let (_, treatment, _) = validate_draft(&ok).expect("valid");
        assert_eq!(
            treatment,
            TreatmentDto::SpreadOverMonths {
                fund_id: "buf-1".to_owned(),
                months: 3
            }
        );
    }

    #[test]
    fn default_draft_preserves_suggested_transfer_on_direct_submit() {
        use budget_domain::Money;
        use rust_decimal::Decimal;

        let row = PendingRowDto {
            id: "tx-cc-pay".to_owned(),
            date: "2026-12-01".to_owned(),
            amount: Money::from_decimal(Decimal::from(-1200)),
            description: "CHASE CREDIT CRD AUTOPAY".to_owned(),
            account_id: None,
            account_label: None,
            suggested_transfer: true,
            suggested_income: false,
            is_pending: false,
            suggested_pending_match_id: None,
            is_split_part: false,
        };
        let draft = default_draft_for_row(&row, &[]);
        let (cat, treatment, _) = validate_draft(&draft).expect("pre-selected transfer validates");
        assert!(cat.is_none());
        assert_eq!(treatment, TreatmentDto::Transfer);
    }

    #[test]
    fn apply_suggestions_populates_drafts_without_clobbering_user_comments() {
        let mut drafts = std::collections::HashMap::new();
        drafts.insert(
            "tx-piano".to_owned(),
            RowDraft {
                comment: "My custom piano note".to_owned(),
                error: Some("stale error".to_owned()),
                ..Default::default()
            },
        );

        let suggestions = vec![
            TriageSuggestionDto {
                transaction_id: "tx-piano".to_owned(),
                category_id: Some("cat-other".to_owned()),
                treatment: TreatmentDto::SpreadOverMonths {
                    fund_id: "buf-1".to_owned(),
                    months: 4,
                },
                comment: Some("AI note".to_owned()),
                reason: Some("Large non-rent expense — spread over 4 months".to_owned()),
                matched_pending_id: None,
            },
            TriageSuggestionDto {
                transaction_id: "tx-cc".to_owned(),
                category_id: None,
                treatment: TreatmentDto::Transfer,
                comment: None,
                reason: Some("Card payment".to_owned()),
                matched_pending_id: None,
            },
        ];

        let active_ids: std::collections::HashSet<String> =
            ["tx-piano".to_owned(), "tx-cc".to_owned()]
                .into_iter()
                .collect();
        let applied = apply_suggestions_to_drafts(&mut drafts, &suggestions, &active_ids);
        assert_eq!(applied, 2);

        let piano = drafts.get("tx-piano").expect("piano draft");
        assert_eq!(piano.category_id, "cat-other");
        assert_eq!(piano.treatment, TreatmentChoice::SpreadOverMonths);
        assert_eq!(piano.fund_id, "buf-1");
        assert_eq!(piano.months, "4");
        assert_eq!(piano.comment, "My custom piano note");
        assert!(piano.error.is_none());
        assert_eq!(
            piano.ai_reason.as_deref(),
            Some("Large non-rent expense — spread over 4 months")
        );

        let cc = drafts.get("tx-cc").expect("cc draft");
        assert_eq!(cc.treatment, TreatmentChoice::Transfer);
        assert!(cc.category_id.is_empty());
    }

    fn closed_row(id: &str, cents: i64, suggested: Option<&str>) -> PendingRowDto {
        PendingRowDto {
            id: id.to_owned(),
            date: "2026-12-05".to_owned(),
            amount: budget_domain::Money::from_minor(cents),
            description: "AMZN Mktp US".to_owned(),
            account_id: None,
            account_label: None,
            suggested_transfer: false,
            suggested_income: false,
            is_pending: false,
            suggested_pending_match_id: suggested.map(str::to_owned),
            is_split_part: false,
        }
    }

    fn open_charge(id: &str, cents: i64, desc: &str, cat: Option<&str>) -> OpenPendingChargeDto {
        OpenPendingChargeDto {
            id: id.to_owned(),
            date: "2026-12-03".to_owned(),
            amount: budget_domain::Money::from_minor(cents),
            description: desc.to_owned(),
            status: "pending".to_owned(),
            category_id: cat.map(str::to_owned),
            comment: Some("USB-C cable".to_owned()),
        }
    }

    #[test]
    fn suggested_match_prefills_settlement_category_and_note() {
        let row = closed_row("tx-1", -2_399, Some("p-1"));
        let open = vec![open_charge("p-1", -2_399, "Amazon order", Some("cat-shop"))];
        let draft = default_draft_for_row(&row, &open);
        assert_eq!(draft.settles_pending_id, "p-1");
        assert!(!draft.settles_touched, "a suggestion is not a user choice");
        assert_eq!(draft.category_id, "cat-shop");
        assert_eq!(draft.comment, "USB-C cable");
        assert_eq!(settles_for_submit(&row, &draft).as_deref(), Some("p-1"));
    }

    #[test]
    fn stale_or_pending_row_suggestions_are_ignored() {
        // Suggested id no longer open -> nothing pre-selected.
        let row = closed_row("tx-1", -2_399, Some("gone"));
        let draft = default_draft_for_row(&row, &[]);
        assert!(draft.settles_pending_id.is_empty());

        // A row that is itself pending never settles another charge.
        let mut pending_row = closed_row("tx-2", -2_399, Some("p-1"));
        pending_row.is_pending = true;
        let open = vec![open_charge("p-1", -2_399, "Amazon order", None)];
        let draft = default_draft_for_row(&pending_row, &open);
        assert!(draft.settles_pending_id.is_empty());
        let mut forced = draft;
        forced.settles_pending_id = "p-1".to_owned();
        assert!(settles_for_submit(&pending_row, &forced).is_none());
    }

    #[test]
    fn choosing_none_clears_the_settlement_and_marks_it_touched() {
        let row = closed_row("tx-1", -2_399, Some("p-1"));
        let open = vec![open_charge("p-1", -2_399, "Amazon order", None)];
        let mut draft = default_draft_for_row(&row, &open);
        apply_pending_choice(&mut draft, "", &open);
        assert!(draft.settles_pending_id.is_empty());
        assert!(draft.settles_touched);
        assert!(settles_for_submit(&row, &draft).is_none());
    }

    #[test]
    fn auto_fill_never_overrides_a_hand_picked_pending_charge() {
        let mut drafts = std::collections::HashMap::new();
        drafts.insert(
            "tx-1".to_owned(),
            RowDraft {
                settles_pending_id: String::new(),
                settles_touched: true,
                ..Default::default()
            },
        );
        let suggestions = vec![TriageSuggestionDto {
            transaction_id: "tx-1".to_owned(),
            category_id: None,
            treatment: TreatmentDto::PayDirectly,
            comment: None,
            reason: None,
            matched_pending_id: Some("p-1".to_owned()),
        }];
        let active: std::collections::HashSet<String> = ["tx-1".to_owned()].into_iter().collect();
        apply_suggestions_to_drafts(&mut drafts, &suggestions, &active);
        assert!(drafts["tx-1"].settles_pending_id.is_empty());
    }

    #[test]
    fn untouched_suggestions_claim_charges_until_the_row_has_a_draft() {
        let suggested: HashMap<String, String> = [
            ("row-a".to_owned(), "p-1".to_owned()),
            ("row-b".to_owned(), "p-2".to_owned()),
        ]
        .into_iter()
        .collect();
        let mut drafts: HashMap<String, RowDraft> = HashMap::new();

        // Untouched: row-b's suggestion is claimed from row-a's view, never its own.
        let from_a = claimed_by_other_rows("row-a", &drafts, &suggested);
        assert_eq!(from_a, ["p-2".to_owned()].into_iter().collect());

        // Once row-b has a draft, its explicit choice wins (here: "none").
        drafts.insert("row-b".to_owned(), RowDraft::default());
        assert!(claimed_by_other_rows("row-a", &drafts, &suggested).is_empty());

        // A draft that picked a different charge claims that one instead.
        drafts.insert(
            "row-b".to_owned(),
            RowDraft {
                settles_pending_id: "p-9".to_owned(),
                ..Default::default()
            },
        );
        let from_a = claimed_by_other_rows("row-a", &drafts, &suggested);
        assert_eq!(from_a, ["p-9".to_owned()].into_iter().collect());
    }

    #[test]
    fn picker_filters_by_text_hides_claimed_charges_and_sorts_by_amount() {
        let row = closed_row("tx-1", -2_399, None);
        let open = vec![
            open_charge("p-far", -9_000, "Amazon order big", None),
            open_charge("p-near", -2_399, "Amazon order cable", None),
            open_charge("p-coffee", -500, "Blue Bottle", None),
            open_charge("p-claimed", -2_399, "Amazon dup", None),
        ];
        let claimed: HashSet<String> = ["p-claimed".to_owned()].into_iter().collect();

        let all = filter_pending_candidates(&row, &open, "", "", &claimed);
        let ids: Vec<&str> = all.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["p-near", "p-coffee", "p-far"]);

        let amazon = filter_pending_candidates(&row, &open, "amazon", "", &claimed);
        assert_eq!(amazon.len(), 2);

        let by_amount = filter_pending_candidates(&row, &open, "$5.00", "", &claimed);
        assert_eq!(by_amount.len(), 1);
        assert_eq!(by_amount[0].id, "p-coffee");

        // The current selection is always offered even if the filter would hide it.
        let kept = filter_pending_candidates(&row, &open, "zzz", "p-far", &claimed);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, "p-far");
    }
}
