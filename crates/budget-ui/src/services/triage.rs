//! Pull / Pending-inbox / atomic-triage server functions — the BACKEND-3 write
//! side of transaction intake (`SPEC §7`, `§6`, `§4.4`, `§4.9`,
//! `BUDGET-AUTH-GATE-1`, `RUST-DIOXUS-9`).
//!
//! Three gated server functions, each extracting the authenticated user FIRST
//! (`BUDGET-AUTH-GATE-1`) and scoping every operation to that user (`SPEC §9.1`):
//!
//!   - [`pull`] — manually trigger the Plaid cursor sync (`SPEC §6`/§7's "Pull"
//!     button). New SETTLED transactions become visible; Plaid `pending` charges
//!     are excluded (`SPEC §4.4`) by the engine and so never reach the inbox.
//!   - [`get_pending_inbox`] — the triage inbox (`SPEC §7`): every settled,
//!     not-yet-categorized transaction (`status = 'settled'` AND
//!     `category_id IS NULL`). Plaid `pending` rows carry `status = 'pending'` and
//!     are excluded by construction.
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

/// The treatment to apply at triage (`SPEC §7` / `§4.9` / `§4.11`): exactly one of
/// four paths. The wire shape carries the discriminant plus the path-specific
/// parameters; the server fn maps it to the app-services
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
    };

    // A category is required for the three expense treatments and ignored for
    // Transfer (which leaves the inbox via is_transfer=true, SPEC §4.11). Parse it
    // when present; the app-services triage enforces the per-treatment requirement.
    let category_id = match &request.category_id {
        Some(raw) => Some(CategoryId::new(parse_uuid(raw, "category_id")?)),
        None => None,
    };
    if category_id.is_none()
        && treatment != Treatment::Transfer
        && treatment != Treatment::CountAsIncome
    {
        return Err(bad_request(
            "a category is required for every triage treatment except Transfer and CountAsIncome",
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
        Treatment::PayDirectly | Treatment::Transfer | Treatment::CountAsIncome => None,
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
