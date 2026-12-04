//! Pull / Pending-inbox / atomic-triage server functions — the BACKEND-3 write
//! side of transaction intake (`SPEC §7`, `§6`, `§4.4`, `§4.9`,
//! `BUDGET-AUTH-GATE-1`, `RUST-DIOXUS-9`).
//!
//! Gated server functions for transaction intake & triage, each extracting the
//! authenticated user FIRST (`BUDGET-AUTH-GATE-1`) and scoping every operation
//! to that user (`SPEC §9.1`):
//!
//!   - [`pull`] — manually trigger the Plaid cursor sync (`SPEC §6`/§7's "Pull"
//!     button). New SETTLED transactions become visible; Plaid `pending` charges
//!     are excluded (`SPEC §4.4`) by the engine and so never reach the inbox.
//!   - [`scan_bank_csv_folder`] — scan `./imports/bank/` for bank/card CSVs,
//!     scrub sensitive account digits, deduplicate, and archive.
//!   - [`get_pending_inbox`] — the triage inbox (`SPEC §7`): every settled,
//!     not-yet-categorized transaction (`status = 'settled'` AND
//!     `category_id IS NULL`). Plaid `pending` rows carry `status = 'pending'` and
//!     are excluded by construction.
//!   - [`suggest_pending_triage`] — ask Gemini (or offline heuristics under
//!     `AI_MODE=mock`) for validated read-only triage suggestions.
//!   - [`triage_transaction`] — apply, atomically, category + comment + exactly one
//!     treatment (the three `SPEC §4.9` paths) to one pending transaction. After it
//!     succeeds the row has a category and leaves the inbox.
//!
//! ## Money representation (`BUDGET-MONEY-1`)
//!
//! Every monetary field on these DTOs is [`budget_domain::Money`] (Decimal-backed,
//! serde-transparent, exact). No float is computed or stored here.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use budget_domain::Money;

// ---------------------------------------------------------------------------
// DTOs (WASM-clean — compile on both targets)
// ---------------------------------------------------------------------------

/// The outcome of scanning the local bank/card CSV drop-folder
/// (`CSV_IMPORT_DIR`, default `./imports/bank/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsvScanResultDto {
    /// Directory scanned for bank/credit-card CSV files.
    pub folder: String,
    /// Number of CSV files successfully imported and archived (scrubbed).
    pub files_processed: u32,
    /// New settled transactions written into the triage inbox.
    pub imported: u32,
    /// Rows skipped because an identical CSV dedup key already existed.
    pub skipped_duplicates: u32,
    /// Rows skipped because their date preceded `tracking_start_date`.
    pub skipped_before_cutover: u32,
    /// Rows skipped because their status column marked them `Pending`.
    pub skipped_pending: u32,
    /// Total rows now awaiting triage in `/pending`.
    pub pending_inbox_size: u32,
    /// Any per-file errors encountered during the scan.
    pub errors: Vec<String>,
}

/// The outcome of a manual Pull (`SPEC §6`/§7): how many rows the cursor sync
/// added / modified / removed, plus the resulting inbox size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullResultDto {
    /// New transactions ingested by this pull.
    pub added: u32,
    /// Existing transactions updated in place (e.g. pending -> settled).
    pub modified: u32,
    /// Transactions removed by Plaid.
    pub removed: u32,
    /// The number of rows now awaiting triage (settled + uncategorized).
    pub pending_inbox_size: u32,
}

/// One row in the triage inbox (`SPEC §7`): a settled, not-yet-categorized bank
/// charge. Read-only here; the user assigns category + comment + treatment via
/// [`triage_transaction`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRowDto {
    /// Stable transaction id — the triage target.
    pub id: String,
    /// Transaction date (ISO `YYYY-MM-DD`).
    pub date: String,
    /// Signed amount (`Money`; negative = expense).
    pub amount: Money,
    /// Plaid / merchant description (read-only).
    pub description: String,
    /// The linked account id, if any (`None` for a manual/unlinked row).
    pub account_id: Option<String>,
    /// `BUDGET-TRANSFER-EXCLUDE-1` / `SPEC §4.11` D10 — the transfer AUTO-SUGGEST.
    /// `true` when Plaid's captured category indicates a credit-card payment or an
    /// account-to-account transfer; the UI pre-selects the Transfer treatment for the
    /// user to confirm. SUGGESTION ONLY — never auto-applied (the server never sets
    /// `is_transfer` from it).
    pub suggested_transfer: bool,
    /// `BUDGET-POINTS-INCOME-1` / `SPEC §4.12` — the income AUTO-SUGGEST. `true` when
    /// Plaid's captured category indicates a points/cashback redemption or other
    /// unplanned inflow; the UI pre-selects the "Count as income" treatment for the
    /// user to confirm. SUGGESTION ONLY — never auto-applied (the server never sets
    /// `income_kind` from it).
    pub suggested_income: bool,
}

/// One selectable fund for the triage treatment pickers (`SPEC §4.9`). Surfaced
/// by [`list_funds`] so the UI can offer a fund target for the two fund-backed
/// treatments and label each one's kind + current balance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FundDto {
    /// Stable fund id — the treatment target.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Fund kind as a lowercase label (`"buffer"` / `"surplus"`). `SpreadOverMonths`
    /// (buffer-financing) requires a `"buffer"` fund; the UI uses this to gate which
    /// funds it offers for that treatment.
    pub kind: String,
    /// `true` for the buffer (`compulsory_repayment = true`) pool — the only kind
    /// valid for `SpreadOverMonths`.
    pub is_buffer: bool,
    /// Current balance (`Money`; signed, normally positive).
    pub balance: Money,
}

/// The treatment to apply at triage (`SPEC §7` / `§4.8` / `§4.9` / `§4.11` /
/// `§4.12`): exactly one of six paths. The wire shape carries the discriminant
/// plus the path-specific parameters; the server fn maps it to the app-services
/// [`budget_app_services::Treatment`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TreatmentDto {
    /// (a) Pay from a savings/surplus fund accrual — a fund draw. Carries the fund
    /// id.
    PayFromSavings {
        /// The savings/surplus fund to draw down.
        fund_id: String,
    },
    /// (b) Spread over the next few months — buffer-financed (D7). Carries the
    /// buffer fund id and the number of compulsory installments.
    SpreadOverMonths {
        /// The buffer fund fronting the cash.
        fund_id: String,
        /// Number of compulsory monthly installments (`>= 1`).
        months: i32,
    },
    /// (c) Pay directly through the budget — a normal in-month expense (the
    /// DEFAULT).
    PayDirectly,
    /// (d) Transfer / card payment — NOT an expense (`SPEC §4.11` D10,
    /// `BUDGET-TRANSFER-EXCLUDE-1`). Sets `is_transfer = true` and removes the row
    /// from the inbox without a category; no fund/obligation is touched. Carries no
    /// parameters; `category_id` on the request is ignored for this treatment.
    Transfer,
    /// (e) Count as income — a points/cashback redemption or other unplanned inflow
    /// (`SPEC §4.12`, `BUDGET-POINTS-INCOME-1`). Sets `income_kind = New` and removes
    /// the row from the inbox without a category; no fund/obligation is touched. The
    /// row nets into the rolling Other via the D5 income term. Carries no parameters;
    /// `category_id` on the request is ignored for this treatment.
    CountAsIncome,
    /// (f) Paycheck / budgeted income (`SPEC §4.8`). Sets `income_kind = Budgeted`
    /// and removes the row from the inbox without a category so it reconciles
    /// against `expected_income` at month rollover and is never double-counted as
    /// unexpected income.
    BudgetedIncome,
}

/// The input to one atomic triage (`SPEC §7`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageRequestDto {
    /// The pending transaction to triage.
    pub transaction_id: String,
    /// The category to assign. Required for the three expense treatments
    /// (categorizing removes the row from the inbox); `None` for
    /// [`TreatmentDto::Transfer`], which removes the row via `is_transfer = true`
    /// instead (`SPEC §4.11` D10).
    pub category_id: Option<String>,
    /// An optional free-text comment (`transactions.comment`).
    pub comment: Option<String>,
    /// The single treatment to apply.
    pub treatment: TreatmentDto,
}

/// The result of a successful triage (`SPEC §7`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageResultDto {
    /// The triaged transaction id (now categorized, out of the inbox).
    pub transaction_id: String,
    /// The repayment obligation id created for a `SpreadOverMonths` treatment;
    /// `None` for the other treatments.
    pub obligation_id: Option<String>,
}

/// One AI-generated triage suggestion for a single pending row. Suggestion ONLY
/// — applied to the local UI draft map so the user can review and confirm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageSuggestionDto {
    /// Target pending transaction id.
    pub transaction_id: String,
    /// Suggested category id (`None` for `Transfer` / `CountAsIncome` or when
    /// no confident category matched).
    pub category_id: Option<String>,
    /// Suggested treatment (defaults to `PayDirectly`; flags large non-rent
    /// expenses as `SpreadOverMonths` or `PayFromSavings` when appropriate).
    pub treatment: TreatmentDto,
    /// Optional short suggested comment.
    pub comment: Option<String>,
    /// Short rationale displayed beside the row to explain the suggestion.
    pub reason: Option<String>,
}

/// The response of [`suggest_pending_triage`]: validated suggestions for the
/// current pending inbox plus the model identifier that produced them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoFillTriageResultDto {
    /// Validated per-row suggestions (never auto-persisted).
    pub suggestions: Vec<TriageSuggestionDto>,
    /// The Gemini model id (or `"mock-heuristic"` under `AI_MODE=mock`).
    pub model_used: String,
    /// Total pending rows currently in the inbox.
    pub total_pending: u32,
}

// ---------------------------------------------------------------------------
// Server functions (native only; the `#[server]` macro strips the body on wasm)
// ---------------------------------------------------------------------------

/// Manually trigger the Plaid cursor sync (`SPEC §6`/§7 "Pull"), gated by session
/// auth (`BUDGET-AUTH-GATE-1`).
///
/// Pulls everything new since the last cursor for the authenticated user. New
/// SETTLED transactions become visible (and, if uncategorized, enter the triage
/// inbox); Plaid `pending` charges are excluded from budget math (`SPEC §4.4`) and
/// never reach the inbox. `today` is resolved in the home timezone (D2) so the
/// rolling reconcile window is deterministic.
///
/// # Errors
///
/// `ServerFnError` (HTTP 401) when there is no valid session; HTTP 503 when Plaid
/// is not configured (no credentials / vault); HTTP 500 on any Plaid or
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn pull() -> Result<PullResultDto, dioxus::prelude::ServerFnError> {
    use crate::server_state::TriageState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = TriageState::extract().await?;

    let Some(plaid) = state.plaid.clone() else {
        return Err(dioxus::prelude::ServerFnError::ServerError {
            message: "bank sync is not configured on this deployment".to_owned(),
            code: 503,
            details: None,
        });
    };

    // Today in the home timezone (D2, ARCH-UTC-TIMESTAMPS-1): the reconcile-window
    // lower bound is a calendar date, resolved in America/New_York.
    let today = home_today();

    let summary = plaid
        .sync_user(user.id(), today)
        .await
        .map_err(|e| plaid_error(&e))?;

    // The resulting inbox size, so the UI can badge the Pending tab in one round
    // trip.
    let inbox = state
        .triage
        .pending_inbox(user.id())
        .await
        .map_err(|e| domain_error(&e))?;

    Ok(PullResultDto {
        added: u32::try_from(summary.added).unwrap_or(u32::MAX),
        modified: u32::try_from(summary.modified).unwrap_or(u32::MAX),
        removed: u32::try_from(summary.removed).unwrap_or(u32::MAX),
        pending_inbox_size: u32::try_from(inbox.len()).unwrap_or(u32::MAX),
    })
}

/// Scan the local bank/credit-card CSV drop-folder (`CSV_IMPORT_DIR`, default
/// `./imports/bank/`), deduplicate against existing transactions, skip rows
/// before `tracking_start_date` (`BUDGET-CUTOVER-1`) or marked `Pending`
/// (`BUDGET-STATUS-DRIVES-INCLUSION-1`), archive processed files into
/// `<folder>/processed/`, and return the summary (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// `ServerFnError` (HTTP 401) without a valid session; HTTP 500 on I/O or
/// persistence failures.
#[allow(clippy::unused_async)]
#[server]
pub async fn scan_bank_csv_folder() -> Result<CsvScanResultDto, dioxus::prelude::ServerFnError> {
    use std::path::PathBuf;
    use std::sync::Arc;

    use budget_app_services::CsvImportService;

    use crate::server_state::{AppState, MonthViewState, TriageState};
    use crate::services::gate::require_authed_user;

    use dioxus::fullstack::FullstackContext;
    use dioxus::fullstack::axum::Extension;

    let user = require_authed_user().await?;
    let Extension(app) = FullstackContext::extract::<Extension<AppState>, _>()
        .await
        .map_err(|_| dioxus::prelude::ServerFnError::ServerError {
            message: "app state unavailable (wiring fault)".to_owned(),
            code: 500,
            details: None,
        })?;
    let month_view = MonthViewState::extract().await?;
    let triage = TriageState::extract().await?;

    let folder_str =
        std::env::var("CSV_IMPORT_DIR").unwrap_or_else(|_| "./imports/bank".to_owned());
    let dir = PathBuf::from(&folder_str);
    std::fs::create_dir_all(&dir).map_err(|e| dioxus::prelude::ServerFnError::ServerError {
        message: format!("could not create CSV import folder '{folder_str}': {e}"),
        code: 500,
        details: None,
    })?;

    let mut csv_files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| dioxus::prelude::ServerFnError::ServerError {
            message: format!("could not read CSV import folder '{folder_str}': {e}"),
            code: 500,
            details: None,
        })?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
        })
        .collect();
    csv_files.sort();

    let importer = CsvImportService::new(
        Arc::clone(&app.users),
        Arc::clone(&month_view.months),
        Arc::clone(&month_view.transactions),
        Arc::clone(&month_view.lifecycle),
    );

    let processed_dir = dir.join("processed");
    let mut files_processed: usize = 0;
    let mut imported: usize = 0;
    let mut skipped_duplicates: usize = 0;
    let mut skipped_before_cutover: usize = 0;
    let mut skipped_pending: usize = 0;
    let mut errors = Vec::new();

    for (file_idx, path) in csv_files.into_iter().enumerate() {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                errors.push(format!("{}: read error ({e})", path.display()));
                continue;
            }
        };

        // Use a stable tag ("bank") rather than raw date-stamped filenames so
        // overlapping exports (`Chase_Jan15.csv`, `Chase_Jan22.csv`) deduplicate
        // reliably and raw filenames never affect hashing.
        match importer.import_csv_text(user.id(), "bank", &text).await {
            Ok(summary) => {
                let total_seen = summary.imported
                    + summary.skipped_duplicates
                    + summary.skipped_before_cutover
                    + summary.skipped_pending;
                if total_seen == 0 {
                    errors.push(format!(
                        "{}: no recognizable bank CSV rows found (file left in folder)",
                        path.display()
                    ));
                    continue;
                }
                imported += summary.imported;
                skipped_duplicates += summary.skipped_duplicates;
                skipped_before_cutover += summary.skipped_before_cutover;
                skipped_pending += summary.skipped_pending;

                if let Err(e) = std::fs::create_dir_all(&processed_dir) {
                    errors.push(format!("create processed dir failed: {e}"));
                    continue;
                }
                // Archive with a sanitized filename (never carry bank filenames
                // containing card/account digits into processed/).
                let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
                let dest = processed_dir.join(format!("{ts}_bank_{file_idx}.csv"));
                let scrubbed = budget_app_services::sanitize_csv_for_archive(&text);
                if let Err(e) =
                    std::fs::write(&dest, scrubbed).and_then(|()| std::fs::remove_file(&path))
                {
                    errors.push(format!("{}: archive failed ({e})", path.display()));
                } else {
                    files_processed += 1;
                }
            }
            Err(e) => errors.push(format!("{}: import error ({e})", path.display())),
        }
    }

    let inbox = triage
        .triage
        .pending_inbox(user.id())
        .await
        .map_err(|e| domain_error(&e))?;

    Ok(CsvScanResultDto {
        folder: folder_str,
        files_processed: u32::try_from(files_processed).unwrap_or(u32::MAX),
        imported: u32::try_from(imported).unwrap_or(u32::MAX),
        skipped_duplicates: u32::try_from(skipped_duplicates).unwrap_or(u32::MAX),
        skipped_before_cutover: u32::try_from(skipped_before_cutover).unwrap_or(u32::MAX),
        skipped_pending: u32::try_from(skipped_pending).unwrap_or(u32::MAX),
        pending_inbox_size: u32::try_from(inbox.len()).unwrap_or(u32::MAX),
        errors,
    })
}

/// Fetch the triage inbox for the authenticated user (`SPEC §7`), gated by session
/// auth (`BUDGET-AUTH-GATE-1`).
///
/// Returns every settled, not-yet-categorized transaction (`status = 'settled'`
/// AND `category_id IS NULL`), oldest first. Plaid `pending` charges (`SPEC §4.4`)
/// carry `status = 'pending'` and are excluded by construction.
///
/// # Errors
///
/// `ServerFnError` (HTTP 401) when there is no valid session; HTTP 500 on any
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn get_pending_inbox() -> Result<Vec<PendingRowDto>, dioxus::prelude::ServerFnError> {
    use crate::server_state::TriageState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = TriageState::extract().await?;

    let rows = state
        .triage
        .pending_inbox(user.id())
        .await
        .map_err(|e| domain_error(&e))?;

    Ok(rows
        .into_iter()
        .map(|p| PendingRowDto {
            id: p.id.to_string(),
            date: p.date.to_string(),
            amount: p.amount,
            description: p.description,
            account_id: p.account_id.map(|a| a.to_string()),
            // SPEC §4.11 D10: pass the server-computed transfer suggestion through to
            // the wire so the UI can pre-select the Transfer treatment (never the
            // server auto-applying it).
            suggested_transfer: p.suggested_transfer,
            // SPEC §4.12: likewise pass the income suggestion through (never auto-applied).
            suggested_income: p.suggested_income,
        })
        .collect())
}

/// List the authenticated user's funds (`SPEC §4.9`), gated by session auth
/// (`BUDGET-AUTH-GATE-1`).
///
/// The triage UI offers these as the fund target for the two fund-backed
/// treatments: `PayFromSavings` accepts any fund; `SpreadOverMonths`
/// (buffer-financing) requires a `buffer` fund (`is_buffer = true`). Returning all
/// funds with their kind lets the UI gate the picker. No money math runs here —
/// the `Money` balance crosses the wire as an exact Decimal (`BUDGET-MONEY-1`).
///
/// # Errors
///
/// `ServerFnError` (HTTP 401) when there is no valid session; HTTP 500 on any
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn list_funds() -> Result<Vec<FundDto>, dioxus::prelude::ServerFnError> {
    use budget_domain::FundKind;

    use crate::server_state::TriageState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = TriageState::extract().await?;

    let funds = state
        .triage
        .list_funds(user.id())
        .await
        .map_err(|e| domain_error(&e))?;

    Ok(funds
        .into_iter()
        .map(|f| FundDto {
            id: f.id.to_string(),
            name: f.name,
            kind: match f.kind {
                FundKind::Buffer => "buffer".to_owned(),
                FundKind::Surplus => "surplus".to_owned(),
            },
            is_buffer: matches!(f.kind, FundKind::Buffer),
            balance: f.balance,
        })
        .collect())
}

/// Atomically triage one pending transaction (`SPEC §7`), gated by session auth
/// (`BUDGET-AUTH-GATE-1`).
///
/// Sets category + comment and applies exactly one treatment in ONE unit of work
/// (`SERVICE-TX-1`). The treatment is one of the three `SPEC §4.9` paths; each
/// counts the money exactly once (`BUDGET-NO-DOUBLE-CHARGE-1`). After success the
/// row has a category and leaves the inbox.
///
/// # Errors
///
/// `ServerFnError` (HTTP 401) when there is no valid session; HTTP 400 on a
/// malformed id / illegal treatment (e.g. a non-buffer fund for `SpreadOverMonths`,
/// or triaging an already-categorized or Plaid `pending` row); HTTP 500 on any
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn triage_transaction(
    request: TriageRequestDto,
) -> Result<TriageResultDto, dioxus::prelude::ServerFnError> {
    use budget_app_services::{Treatment, TriageInput};
    use budget_domain::ids::{CategoryId, FundId, TransactionId};

    use crate::server_state::TriageState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = TriageState::extract().await?;

    // Parse the wire ids into domain newtypes (a malformed id is a 400, never a
    // data reach).
    let transaction_id = TransactionId::new(parse_uuid(&request.transaction_id, "transaction_id")?);
    let treatment = match request.treatment {
        TreatmentDto::PayDirectly => Treatment::PayDirectly,
        TreatmentDto::PayFromSavings { fund_id } => Treatment::PayFromSavings {
            fund_id: FundId::new(parse_uuid(&fund_id, "fund_id")?),
        },
        TreatmentDto::SpreadOverMonths { fund_id, months } => {
            if months < 1 {
                return Err(bad_request("months must be at least 1"));
            }
            Treatment::SpreadOverMonths {
                fund_id: FundId::new(parse_uuid(&fund_id, "fund_id")?),
                months,
            }
        }
        // SPEC §4.11 D10: Transfer takes no fund/category; the flag removes the row.
        TreatmentDto::Transfer => Treatment::Transfer,
        // SPEC §4.12: CountAsIncome takes no fund/category; income_kind removes the row.
        TreatmentDto::CountAsIncome => Treatment::CountAsIncome,
        // SPEC §4.8: BudgetedIncome takes no fund/category; reconciles vs expected income.
        TreatmentDto::BudgetedIncome => Treatment::BudgetedIncome,
    };

    // A category is required for the three expense treatments and ignored for
    // Transfer / income treatments. Parse it when present; the app-services
    // triage enforces the per-treatment requirement.
    let category_id = match &request.category_id {
        Some(raw) => Some(CategoryId::new(parse_uuid(raw, "category_id")?)),
        None => None,
    };
    if category_id.is_none()
        && !matches!(
            treatment,
            Treatment::Transfer | Treatment::CountAsIncome | Treatment::BudgetedIncome
        )
    {
        return Err(bad_request(
            "a category is required for every triage treatment except Transfer and income",
        ));
    }

    let input = TriageInput {
        transaction_id,
        category_id,
        comment: request.comment,
        treatment,
    };

    // Defense in depth (SPEC §9.1): confirm the transaction belongs to the
    // authenticated user before mutating it. The triage service loads the row;
    // verify ownership here against the inbox scope so a forged id for another
    // user's row cannot be triaged. (Single-user today, but the gate is unconditional.)
    let owned = state
        .triage
        .pending_inbox(user.id())
        .await
        .map_err(|e| domain_error(&e))?
        .into_iter()
        .any(|p| p.id == transaction_id);
    if !owned {
        return Err(bad_request(
            "transaction is not in your pending triage inbox",
        ));
    }

    // Defense in depth (SPEC §9.1): the two fund-backed treatments carry a
    // wire-supplied `fund_id` that names a fund to DEBIT. The `owned` check above
    // only proves the transaction is the caller's; it says nothing about the fund.
    // Without this, an authenticated user could triage their OWN transaction with
    // ANOTHER user's `fund_id` and the app-services layer (which loads the fund by
    // bare id with no user filter) would happily debit it. Verify the fund is in
    // the caller's own fund list before it ever reaches `triage`.
    let treatment_fund_id = match &input.treatment {
        Treatment::PayFromSavings { fund_id } | Treatment::SpreadOverMonths { fund_id, .. } => {
            Some(*fund_id)
        }
        Treatment::PayDirectly
        | Treatment::Transfer
        | Treatment::CountAsIncome
        | Treatment::BudgetedIncome => None,
    };
    if let Some(fund_id) = treatment_fund_id {
        let fund_owned = state
            .triage
            .list_funds(user.id())
            .await
            .map_err(|e| domain_error(&e))?
            .into_iter()
            .any(|f| f.id == fund_id);
        if !fund_owned {
            return Err(bad_request("fund is not one of your funds"));
        }
    }

    let outcome = state
        .triage
        .triage(input, chrono::Utc::now())
        .await
        .map_err(|e| domain_error(&e))?;

    Ok(TriageResultDto {
        transaction_id: outcome.transaction_id.to_string(),
        obligation_id: outcome.obligation_id.map(|o| o.to_string()),
    })
}

/// Ask Gemini (or the offline deterministic heuristic under `AI_MODE=mock`) to
/// pre-fill category, treatment, and rationale suggestions for the current
/// pending triage inbox (`BUDGET-AUTH-GATE-1`, `ORCH-MODEL-TIERING-1`).
///
/// **Never mutates any transaction.** Returns validated suggestions only so the
/// user can review and click Triage on each row to confirm.
///
/// # Errors
/// `ServerFnError` (HTTP 401) without a valid session; HTTP 429 when Gemini is
/// rate-limited; HTTP 503 when Gemini / AI state is unavailable or unconfigured;
/// HTTP 500 on persistence or decode failures.
#[allow(clippy::unused_async)]
#[server]
pub async fn suggest_pending_triage()
-> Result<AutoFillTriageResultDto, dioxus::prelude::ServerFnError> {
    use crate::server_state::{MonthViewState, PortfolioState, TriageState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let triage = TriageState::extract().await?;
    let month_view = MonthViewState::extract().await?;
    let portfolio = PortfolioState::extract().await.map_err(|_| {
        dioxus::prelude::ServerFnError::ServerError {
            message:
                "AI auto-fill is not configured on this server (check AI_MODE and GEMINI_API_KEY)"
                    .to_owned(),
            code: 503,
            details: None,
        }
    })?;

    // Independent reads run concurrently (ARCH-PARALLEL-INDEPENDENT-1).
    let (inbox, funds, current_budget) = tokio::try_join!(
        async {
            triage
                .triage
                .pending_inbox(user.id())
                .await
                .map_err(|e| domain_error(&e))
        },
        async {
            triage
                .triage
                .list_funds(user.id())
                .await
                .map_err(|e| domain_error(&e))
        },
        async {
            let today = home_today();
            let active = month_view
                .budgets
                .find_active_for_date(user.id(), today)
                .await
                .map_err(|e| dioxus::prelude::ServerFnError::ServerError {
                    message: e.to_string(),
                    code: 500,
                    details: None,
                })?;
            if active.is_some() {
                Ok(active)
            } else {
                month_view
                    .budgets
                    .find_current(user.id())
                    .await
                    .map_err(|e| dioxus::prelude::ServerFnError::ServerError {
                        message: e.to_string(),
                        code: 500,
                        details: None,
                    })
            }
        },
    )?;

    let total_pending = u32::try_from(inbox.len()).unwrap_or(u32::MAX);
    if inbox.is_empty() {
        return Ok(AutoFillTriageResultDto {
            suggestions: Vec::new(),
            model_used: "none".to_owned(),
            total_pending: 0,
        });
    }

    let today = home_today();
    let categories = match current_budget {
        Some(budget) => month_view
            .budgets
            .list_categories(budget.id)
            .await
            .map_err(|e| dioxus::prelude::ServerFnError::ServerError {
                message: e.to_string(),
                code: 500,
                details: None,
            })?
            .into_iter()
            .filter(|c| c.is_active_on(today))
            .collect(),
        None => Vec::new(),
    };

    let (suggestions, model_used) =
        run_triage_suggester(&portfolio.advisor_mode, inbox, categories, funds).await?;

    Ok(AutoFillTriageResultDto {
        suggestions: suggestions.into_iter().map(suggestion_to_dto).collect(),
        model_used,
        total_pending,
    })
}

// ---------------------------------------------------------------------------
// Helpers (server-only)
// ---------------------------------------------------------------------------

/// Today's calendar date in the home timezone (`America/New_York`, D2,
/// `ARCH-UTC-TIMESTAMPS-1`). The reconcile-window lower bound is a calendar date,
/// so it is resolved in the home zone, not UTC.
#[cfg(feature = "server")]
fn home_today() -> chrono::NaiveDate {
    use chrono::TimeZone;
    chrono_tz::America::New_York
        .from_utc_datetime(&chrono::Utc::now().naive_utc())
        .date_naive()
}

/// Parse a wire UUID string, mapping a malformed value to an opaque HTTP 400.
#[cfg(feature = "server")]
fn parse_uuid(raw: &str, field: &str) -> Result<uuid::Uuid, dioxus::prelude::ServerFnError> {
    uuid::Uuid::parse_str(raw).map_err(|_| bad_request(&format!("malformed {field}")))
}

/// Build an opaque HTTP 400 `ServerFnError` (client error — bad input).
#[cfg(feature = "server")]
fn bad_request(message: &str) -> dioxus::prelude::ServerFnError {
    dioxus::prelude::ServerFnError::ServerError {
        message: message.to_owned(),
        code: 400,
        details: None,
    }
}

/// Map a domain error to an HTTP 500 `ServerFnError`. The message carries the
/// error text for server logs; it reveals no user data and no secret.
#[cfg(feature = "server")]
fn domain_error(e: &budget_domain::DomainError) -> dioxus::prelude::ServerFnError {
    dioxus::prelude::ServerFnError::ServerError {
        message: e.to_string(),
        code: 500,
        details: None,
    }
}

/// Map a Plaid error to an HTTP 500 `ServerFnError` (server logs only; no secret
/// material is in a `PlaidError` variant by construction).
#[cfg(feature = "server")]
fn plaid_error(e: &budget_domain::plaid_api::PlaidError) -> dioxus::prelude::ServerFnError {
    dioxus::prelude::ServerFnError::ServerError {
        message: e.to_string(),
        code: 500,
        details: None,
    }
}

/// Scrub pending descriptions and run either the offline heuristic or live
/// Gemini triage suggester, returning validated suggestions + model id.
#[cfg(feature = "server")]
async fn run_triage_suggester(
    advisor_mode: &crate::server_state::PortfolioAdvisorMode,
    inbox: Vec<budget_app_services::PendingTransaction>,
    categories: Vec<budget_domain::Category>,
    funds: Vec<budget_domain::Fund>,
) -> Result<(Vec<budget_infrastructure::TriageSuggestion>, String), dioxus::prelude::ServerFnError>
{
    use std::sync::Arc;

    use budget_domain::FundKind;
    use budget_domain::enums::CategoryGrp;
    use budget_infrastructure::{
        GeminiTriageSuggester, TriagePromptCategory, TriagePromptFund, TriagePromptRow,
        suggest_triage_heuristic,
    };

    use crate::server_state::PortfolioAdvisorMode;
    use crate::services::portfolio_review::allowed_model_ids;

    // Defense-in-depth: re-scrub descriptions before any outbound AI call so no
    // account/card digits ever leave the local host.
    let prompt_rows: Vec<TriagePromptRow> = inbox
        .into_iter()
        .map(|p| TriagePromptRow {
            id: p.id.to_string(),
            date: p.date.to_string(),
            amount: p.amount,
            description: budget_app_services::strip_sensitive_account_info(&p.description),
            suggested_transfer: p.suggested_transfer,
            suggested_income: p.suggested_income,
        })
        .collect();

    let prompt_cats: Vec<TriagePromptCategory> = categories
        .into_iter()
        .map(|c| TriagePromptCategory {
            id: c.id.to_string(),
            name: c.name,
            is_fixed: matches!(c.grp, CategoryGrp::Fixed),
            is_rollover: c.is_rollover_bucket,
            monthly_budget: c.amount,
        })
        .collect();

    let prompt_funds: Vec<TriagePromptFund> = funds
        .into_iter()
        .map(|f| TriagePromptFund {
            id: f.id.to_string(),
            name: f.name,
            is_buffer: matches!(f.kind, FundKind::Buffer),
            balance: f.balance,
        })
        .collect();

    match advisor_mode {
        PortfolioAdvisorMode::Mock => Ok((
            suggest_triage_heuristic(&prompt_rows, &prompt_cats, &prompt_funds),
            "mock-heuristic".to_owned(),
        )),
        PortfolioAdvisorMode::Real { vault } => {
            let allowed = allowed_model_ids();
            let override_env = std::env::var("GEMINI_TRIAGE_MODEL_ID").ok();
            let Some(model_id) = resolve_triage_model_id(&allowed, override_env.as_deref()) else {
                return Err(dioxus::prelude::ServerFnError::ServerError {
                    message: "no Gemini model configured in GEMINI_MODEL_IDS".to_owned(),
                    code: 503,
                    details: None,
                });
            };
            let suggester = GeminiTriageSuggester::new(Arc::clone(vault), model_id.clone());
            let out = suggester
                .suggest(&prompt_rows, &prompt_cats, &prompt_funds)
                .await
                .map_err(|e| {
                    let code = match e {
                        budget_domain::portfolio::AdvisorError::RateLimited(_) => 429,
                        budget_domain::portfolio::AdvisorError::Unavailable(_) => 503,
                        _ => 500,
                    };
                    dioxus::prelude::ServerFnError::ServerError {
                        message: e.to_string(),
                        code,
                        details: None,
                    }
                })?;
            Ok((out, model_id))
        }
    }
}

/// Resolve the Gemini model id for pending-triage auto-fill
/// (`ORCH-MODEL-TIERING-1`, `ORCH-TRAINING-CUTOFF-1`).
///
/// Uses an explicit `GEMINI_TRIAGE_MODEL_ID` override when non-empty (and
/// present in `allowed`, or if `allowed` is empty); otherwise prefers a high-
/// quota `lite` model from `allowed` (e.g. `gemini-3.5-flash-lite`) before
/// falling back to the last/first configured model.
#[cfg(feature = "server")]
pub(crate) fn resolve_triage_model_id(
    allowed: &[String],
    override_env: Option<&str>,
) -> Option<String> {
    if let Some(raw) = override_env.map(str::trim).filter(|s| !s.is_empty())
        && (allowed.is_empty() || allowed.iter().any(|m| m == raw))
    {
        return Some(raw.to_owned());
    }
    allowed
        .iter()
        .find(|m| m.to_ascii_lowercase().contains("lite"))
        .or_else(|| allowed.last())
        .cloned()
}

/// Map a validated infrastructure [`budget_infrastructure::TriageSuggestion`] to
/// the WASM-clean wire [`TriageSuggestionDto`].
#[cfg(feature = "server")]
fn suggestion_to_dto(s: budget_infrastructure::TriageSuggestion) -> TriageSuggestionDto {
    use budget_infrastructure::SuggestedTreatment;

    let treatment = match s.treatment {
        SuggestedTreatment::PayDirectly => TreatmentDto::PayDirectly,
        SuggestedTreatment::PayFromSavings => match s.fund_id {
            Some(fund_id) => TreatmentDto::PayFromSavings { fund_id },
            None => TreatmentDto::PayDirectly,
        },
        SuggestedTreatment::SpreadOverMonths => match (s.fund_id, s.months) {
            (Some(fund_id), Some(months)) if months >= 1 => {
                TreatmentDto::SpreadOverMonths { fund_id, months }
            }
            _ => TreatmentDto::PayDirectly,
        },
        SuggestedTreatment::Transfer => TreatmentDto::Transfer,
        SuggestedTreatment::CountAsIncome => TreatmentDto::CountAsIncome,
        SuggestedTreatment::BudgetedIncome => TreatmentDto::BudgetedIncome,
    };

    TriageSuggestionDto {
        transaction_id: s.transaction_id,
        category_id: s.category_id,
        treatment,
        comment: s.comment,
        reason: s.reason,
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;

    #[test]
    fn resolve_triage_model_id_prefers_lite_tier_from_allow_list() {
        let allowed = vec![
            "gemini-4-hydrogen".to_owned(),
            "gemini-3.8-flash".to_owned(),
            "gemini-3.5-flash-lite".to_owned(),
        ];
        assert_eq!(
            resolve_triage_model_id(&allowed, None).as_deref(),
            Some("gemini-3.5-flash-lite")
        );
    }

    #[test]
    fn resolve_triage_model_id_honors_allow_listed_override_only() {
        let allowed = vec![
            "gemini-4-hydrogen".to_owned(),
            "gemini-3.5-flash-lite".to_owned(),
        ];
        assert_eq!(
            resolve_triage_model_id(&allowed, Some("gemini-4-hydrogen")).as_deref(),
            Some("gemini-4-hydrogen")
        );
        // Unlisted override falls back to the preferred lite model in allow-list.
        assert_eq!(
            resolve_triage_model_id(&allowed, Some("unlisted-model")).as_deref(),
            Some("gemini-3.5-flash-lite")
        );
    }

    #[test]
    fn suggestion_to_dto_maps_spread_and_downgrades_incomplete_variants() {
        use budget_infrastructure::{SuggestedTreatment, TriageSuggestion};

        let spread = suggestion_to_dto(TriageSuggestion {
            transaction_id: "tx-1".to_owned(),
            category_id: Some("cat-1".to_owned()),
            treatment: SuggestedTreatment::SpreadOverMonths,
            fund_id: Some("buf-1".to_owned()),
            months: Some(4),
            comment: None,
            reason: Some("Big purchase".to_owned()),
        });
        assert_eq!(
            spread.treatment,
            TreatmentDto::SpreadOverMonths {
                fund_id: "buf-1".to_owned(),
                months: 4,
            }
        );

        let incomplete = suggestion_to_dto(TriageSuggestion {
            transaction_id: "tx-2".to_owned(),
            category_id: Some("cat-1".to_owned()),
            treatment: SuggestedTreatment::PayFromSavings,
            fund_id: None,
            months: None,
            comment: None,
            reason: None,
        });
        assert_eq!(incomplete.treatment, TreatmentDto::PayDirectly);
    }
}
