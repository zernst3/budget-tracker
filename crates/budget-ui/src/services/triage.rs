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
// The bool flags are independent facts, not a state machine, so separate fields are clearest.
#[allow(clippy::struct_excessive_bools)]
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
    /// Human-readable bank + last-4 label (e.g. `"Bank of America ••••4821"`),
    /// or `None` when no account is linked yet (surfaces a soft warning in triage).
    #[serde(default)]
    pub account_label: Option<String>,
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
    /// `true` when this inbox row is an unposted `Pending` bank charge (vs a
    /// closed `Settled` transaction), so `/pending` can badge it clearly.
    pub is_pending: bool,
    /// CSV / Local mode only: the id of the open pending charge (from
    /// [`list_open_pending_charges`]) this closed row most likely settles, found by
    /// the deterministic matcher (same amount / merchant / nearby date). SUGGESTION
    /// ONLY — the UI pre-selects it and the user confirms on Triage
    /// (`BUDGET-NO-DOUBLE-CHARGE-1`). Always `None` for a row that is itself pending.
    #[serde(default)]
    pub suggested_pending_match_id: Option<String>,
    /// `true` for one part of a split payment (`docs/PLAID_SYNC_DESIGN.md`
    /// §2.11): `/pending` offers "Undo split" instead of "Split or hold".
    #[serde(default)]
    pub is_split_part: bool,
}

/// One OPEN charge already in the ledger that a closed inbox row may settle at
/// triage (CSV / Local mode): a `Pending` row (Paste Pending, the Budget Assistant,
/// or an earlier CSV) or an unmatched `Expected` placeholder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPendingChargeDto {
    /// Stable transaction id — the `settles_pending_id` target.
    pub id: String,
    /// Date (ISO `YYYY-MM-DD`).
    pub date: String,
    /// Signed amount (`Money`; negative = expense).
    pub amount: Money,
    /// Merchant / order description.
    pub description: String,
    /// `"pending"` or `"expected"`.
    pub status: String,
    /// The category already assigned to the open charge, if any — the UI copies it
    /// onto the closed row's draft when the user picks this charge.
    pub category_id: Option<String>,
    /// The note already on the open charge, if any (copied the same way).
    pub comment: Option<String>,
}

/// Summary returned after extracting and importing pasted bank/email pending
/// transactions directly into the `/pending` triage inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastePendingResultDto {
    /// Number of newly imported pending transactions added to `/pending`.
    pub imported: usize,
    /// Number of rows skipped because matching open pending rows already exist.
    pub skipped_duplicates: usize,
    /// Gemini model id used for extraction (`"mock-heuristic"` in mock mode).
    pub model_used: String,
    /// Optional clarification note when the pasted text contained no extractable items.
    pub note: Option<String>,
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
    /// CSV / Local mode only: the open pending charge (an id from
    /// [`list_open_pending_charges`]) this closed row settles. The charge is removed
    /// (or, for an `Expected` placeholder, linked) in the same unit of work so the
    /// purchase counts exactly once (`BUDGET-NO-DOUBLE-CHARGE-1`). Rejected with 409
    /// in Ledger Plaid mode.
    #[serde(default)]
    pub settles_pending_id: Option<String>,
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
    /// The open pending charge this closed row most likely settles (Gemini's
    /// validated match, else the deterministic matcher's). SUGGESTION ONLY.
    #[serde(default)]
    pub matched_pending_id: Option<String>,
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
    if !crate::services::data_source::load_modes(user.id())
        .await?
        .ledger_plaid
    {
        return Err(dioxus::prelude::ServerFnError::ServerError {
            message: "Ledger is in CSV / Local mode; switch the Ledger data source to Plaid to pull bank transactions.".to_owned(),
            code: 409,
            details: None,
        });
    }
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

    // Independent reads run concurrently (ARCH-PARALLEL-INDEPENDENT-1).
    let (rows, open_charges) = tokio::try_join!(
        async {
            state
                .triage
                .pending_inbox(user.id())
                .await
                .map_err(|e| domain_error(&e))
        },
        load_open_pending_for_csv_mode(user.id(), &state),
    )?;
    let suggested_matches = suggest_matches_for_inbox(&rows, &open_charges);

    let account_labels: std::collections::HashMap<budget_domain::ids::AccountId, String> =
        match &state.accounts {
            Some(repo) => repo
                .list_accounts(user.id())
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|a| (a.id, a.display_label()))
                .collect(),
            None => std::collections::HashMap::new(),
        };

    Ok(rows
        .into_iter()
        .map(|p| PendingRowDto {
            id: p.id.to_string(),
            date: p.date.to_string(),
            amount: p.amount,
            description: p.description,
            account_id: p.account_id.map(|a| a.to_string()),
            account_label: p
                .account_id
                .and_then(|aid| account_labels.get(&aid).cloned()),
            // SPEC §4.11 D10: pass the server-computed transfer suggestion through to
            // the wire so the UI can pre-select the Transfer treatment (never the
            // server auto-applying it).
            suggested_transfer: p.suggested_transfer,
            // SPEC §4.12: likewise pass the income suggestion through (never auto-applied).
            suggested_income: p.suggested_income,
            is_pending: p.is_pending,
            suggested_pending_match_id: suggested_matches.get(&p.id).map(ToString::to_string),
            is_split_part: p.is_split_part,
        })
        .collect())
}

/// One recently triaged transaction in the current open month, shown in the
/// collapsible **Recently triaged** section at the bottom of `/pending` so the
/// user can undo a mis-click and send it back to the triage inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentlyTriagedDto {
    /// Transaction UUID string.
    pub id: String,
    /// ISO `YYYY-MM-DD` transaction date.
    pub date: String,
    /// Merchant / transaction description.
    pub description: String,
    /// Exact signed amount (`BUDGET-MONEY-1`).
    pub amount: Money,
    /// `"settled"`, `"pending"`, or `"expected"`.
    pub status: String,
    /// Plain-language summary of how it was triaged (e.g. `"Groceries"`,
    /// `"Transfer"`, `"Count as income"`, `"Held: Sublet Security Deposit"`).
    pub treatment_label: String,
    /// Optional user comment.
    pub comment: Option<String>,
    /// Whether **Undo** is allowed (open month, non-system, non-fund-draw).
    pub can_undo: bool,
}

#[cfg(feature = "server")]
fn build_recently_triaged_dto(
    t: budget_domain::Transaction,
    cat_names: &std::collections::HashMap<budget_domain::CategoryId, String>,
    buffer_financed_ids: &[budget_domain::ids::TransactionId],
    is_open: bool,
) -> RecentlyTriagedDto {
    use budget_domain::enums::{IncomeKind, TransactionStatus};

    let status = match t.status {
        TransactionStatus::Settled => "settled",
        TransactionStatus::Pending => "pending",
        TransactionStatus::Expected => "expected",
    }
    .to_owned();
    let base_label = if let Some(ref label) = t.held_label {
        format!("Held: {label}")
    } else if t.is_transfer {
        "Transfer".to_owned()
    } else if let Some(kind) = t.income_kind {
        match kind {
            IncomeKind::Budgeted => "Paycheck (budgeted income)".to_owned(),
            IncomeKind::New => "Count as income".to_owned(),
        }
    } else if t.is_fund_draw {
        t.category_id
            .and_then(|cid| cat_names.get(&cid))
            .map_or_else(
                || "Paid from savings".to_owned(),
                |n| format!("{n} (savings)"),
            )
    } else {
        t.category_id
            .and_then(|cid| cat_names.get(&cid))
            .cloned()
            .unwrap_or_else(|| "Categorized".to_owned())
    };
    let treatment_label = if t.is_split_part() {
        format!("Split part · {base_label}")
    } else {
        base_label
    };
    let can_undo = is_open && !t.is_fund_draw && !buffer_financed_ids.contains(&t.id);
    RecentlyTriagedDto {
        id: t.id.to_string(),
        date: t.date.to_string(),
        description: t.description,
        amount: t.amount,
        status,
        treatment_label,
        comment: t.comment,
        can_undo,
    }
}

/// List up to 30 most recently triaged transactions in the current open month
/// (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn list_recently_triaged()
-> Result<Vec<RecentlyTriagedDto>, dioxus::prelude::ServerFnError> {
    use chrono::Datelike;

    use crate::server_state::MonthViewState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = MonthViewState::extract().await?;

    let today = chrono::Utc::now()
        .with_timezone(&chrono_tz::America::New_York)
        .date_naive();
    let Some(month) = state
        .months
        .find_by_year_month(
            user.id(),
            today.year(),
            i32::try_from(today.month()).unwrap_or(1),
        )
        .await
        .map_err(|e| internal_error(&e))?
    else {
        return Ok(Vec::new());
    };
    let is_open = month.status == budget_domain::MonthStatus::Open;

    let (txns, categories, buffer_financed_ids) = tokio::try_join!(
        async {
            state
                .transactions
                .list_for_month(month.id)
                .await
                .map_err(|e| internal_error(&e))
        },
        async {
            state
                .budgets
                .list_categories(month.budget_id)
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

    let cat_names: std::collections::HashMap<budget_domain::CategoryId, String> =
        categories.into_iter().map(|c| (c.id, c.name)).collect();
    let split_parents: std::collections::HashSet<budget_domain::ids::TransactionId> =
        txns.iter().filter_map(|t| t.split_parent_id).collect();

    let mut triaged: Vec<budget_domain::Transaction> = txns
        .into_iter()
        .filter(|t| {
            t.is_triaged()
                && !t.is_carryover()
                && !t.is_matched_placeholder()
                && !split_parents.contains(&t.id)
        })
        .collect();
    triaged.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.date.cmp(&a.date))
    });
    triaged.truncate(30);

    Ok(triaged
        .into_iter()
        .map(|t| build_recently_triaged_dto(t, &cat_names, &buffer_financed_ids, is_open))
        .collect())
}

/// Undo a triaged transaction in an open month and send it back to the
/// `/pending` triage inbox (`BUDGET-AUTH-GATE-1`).
///
/// Held-money and split rows delegate to `TriageService::undo_split_or_hold`;
/// normal categorized / transfer / income rows clear `category_id`,
/// `income_kind`, and `is_transfer`.
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on invalid id, closed month, or
/// system/fund-draw row; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn undo_triage_transaction(
    transaction_id: String,
) -> Result<(), dioxus::prelude::ServerFnError> {
    use budget_domain::ids::TransactionId;

    use crate::server_state::{MonthViewState, TriageState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let txn_id = uuid::Uuid::parse_str(transaction_id.trim())
        .map(TransactionId::new)
        .map_err(|_| bad_request("malformed transaction_id"))?;
    let month_state = MonthViewState::extract().await?;

    let Some(mut row) = month_state
        .transactions
        .find_by_id(txn_id)
        .await
        .map_err(|e| internal_error(&e))?
        .filter(|t| t.user_id == user.id())
    else {
        return Err(bad_request("transaction not found"));
    };

    if row.is_held() || row.is_split_part() {
        let triage_state = TriageState::extract().await?;
        return triage_state
            .triage
            .undo_split_or_hold(user.id(), txn_id, chrono::Utc::now())
            .await
            .map_err(|e| domain_error(&e));
    }

    if row.is_carryover() || row.is_fund_draw {
        return Err(bad_request(
            "system or savings-draw rows cannot be undone here",
        ));
    }
    let Some(month) = month_state
        .months
        .find_by_id(row.month_id)
        .await
        .map_err(|e| internal_error(&e))?
    else {
        return Err(bad_request("month not found"));
    };
    if month.status != budget_domain::MonthStatus::Open {
        return Err(bad_request("cannot undo triage in a closed month"));
    }
    let buffer_ids = month_state
        .funds
        .list_buffer_financed_transaction_ids(user.id())
        .await
        .map_err(|e| internal_error(&e))?;
    if buffer_ids.contains(&row.id) {
        return Err(bad_request("spread-payment rows cannot be undone here"));
    }

    row.category_id = None;
    row.income_kind = None;
    row.is_transfer = false;
    row.updated_at = chrono::Utc::now();
    month_state
        .transactions
        .save(&row, None)
        .await
        .map_err(|e| internal_error(&e))?;
    Ok(())
}

/// The authenticated user's OPEN pending charges — the candidates a closed inbox
/// row may settle at triage (`BUDGET-NO-DOUBLE-CHARGE-1`). Empty in Ledger Plaid
/// mode, where Plaid settles pending charges itself.
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn list_open_pending_charges()
-> Result<Vec<OpenPendingChargeDto>, dioxus::prelude::ServerFnError> {
    use budget_domain::enums::TransactionStatus;

    use crate::server_state::TriageState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = TriageState::extract().await?;
    let open = load_open_pending_for_csv_mode(user.id(), &state).await?;
    Ok(open
        .into_iter()
        .map(|t| OpenPendingChargeDto {
            id: t.id.to_string(),
            date: t.date.to_string(),
            amount: t.amount,
            description: t.description,
            status: if t.status == TransactionStatus::Expected {
                "expected".to_owned()
            } else {
                "pending".to_owned()
            },
            category_id: t.category_id.map(|c| c.to_string()),
            comment: t.comment,
        })
        .collect())
}

/// The authenticated user's pending charges entered before the switch to Plaid
/// (Paste Pending, CSV) that no Plaid transaction has taken over yet, oldest
/// first (`docs/PLAID_SYNC_DESIGN.md` §2.10). Empty in CSV / Local mode, where
/// these are ordinary open charges settled at triage.
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn list_pre_plaid_pending_charges()
-> Result<Vec<OpenPendingChargeDto>, dioxus::prelude::ServerFnError> {
    use crate::server_state::TriageState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    if !crate::services::data_source::load_modes(user.id())
        .await?
        .ledger_plaid
    {
        return Ok(Vec::new());
    }
    let state = TriageState::extract().await?;
    let rows = state
        .triage
        .pre_plaid_pending(user.id())
        .await
        .map_err(|e| domain_error(&e))?;
    Ok(rows
        .into_iter()
        .map(|t| OpenPendingChargeDto {
            id: t.id.to_string(),
            date: t.date.to_string(),
            amount: t.amount,
            description: t.description,
            status: "pending".to_owned(),
            category_id: t.category_id.map(|c| c.to_string()),
            comment: t.comment,
        })
        .collect())
}

/// Remove one pending charge entered before the switch to Plaid that never
/// posted (a cancelled hold, or a card Plaid does not cover). Posts the carryover
/// correction its month needs when that month already rolled over. Plaid's own
/// pending charges are never removed by hand.
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on a malformed id, an unknown row,
/// or a row that is not a pre-Plaid pending charge; HTTP 500 on persistence
/// failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn remove_pre_plaid_pending_charge(
    transaction_id: String,
) -> Result<(), dioxus::prelude::ServerFnError> {
    use budget_domain::ids::TransactionId;

    use crate::server_state::TriageState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let id = uuid::Uuid::parse_str(transaction_id.trim())
        .map(TransactionId::new)
        .map_err(|_| bad_request("malformed transaction_id"))?;
    let state = TriageState::extract().await?;
    // A correction lands in the current month; make sure it exists (lazy,
    // idempotent, the same call triage makes).
    let now = chrono::Utc::now();
    if let Ok(month_view) = crate::server_state::MonthViewState::extract().await {
        month_view
            .lifecycle
            .ensure_current_month(user.id(), now)
            .await
            .map_err(|e| domain_error(&e))?;
    }
    state
        .triage
        .remove_pre_plaid_pending(user.id(), id, now)
        .await
        .map_err(|e| match e {
            budget_domain::DomainError::IllegalState(msg) => bad_request(&msg),
            budget_domain::DomainError::Repository(budget_domain::RepositoryError::NotFound) => {
                bad_request("transaction not found")
            }
            other => domain_error(&other),
        })
}

/// Parse raw pasted Bank of America / Synchrony pending tables or order emails
/// via Gemini (with 503 retry + model fallback) and insert each extracted row
/// into the `/pending` triage inbox as `status = Pending, category_id = None`
/// so the user can Auto-Fill and triage them identically to closed CSV items
/// (`BUDGET-AUTH-GATE-1`, `BUDGET-STATUS-DRIVES-INCLUSION-1`).
///
/// # Errors
/// HTTP 401 when unauthenticated; HTTP 400 on blank/oversized paste; HTTP 503/429
/// when Gemini is temporarily unavailable across all configured models; HTTP 500
/// on persistence failure.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn import_pasted_pending(
    raw_text: String,
) -> Result<PastePendingResultDto, dioxus::prelude::ServerFnError> {
    use std::collections::{HashMap, HashSet};

    use budget_domain::enums::{TransactionSource, TransactionStatus};
    use budget_domain::ids::{MonthId, TransactionId};
    use budget_domain::transaction::Transaction;
    use budget_infrastructure::{AssistantAction, normalize_merchant_key};
    use chrono::{NaiveDate, Utc};

    use crate::server_state::{MonthViewState, PortfolioState, TriageState};
    use crate::services::assistant::{
        consume_existing_pending_dup, load_assistant_context, resolve_open_month_for_write,
        run_assistant_proposer,
    };
    use crate::services::gate::require_authed_user;

    const MAX_PASTE_CHARS: usize = 8_000;

    let user = require_authed_user().await?;
    crate::services::data_source::require_ledger_csv_mode(user.id(), "Paste Pending").await?;
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return Err(bad_request("paste at least one pending transaction"));
    }
    if trimmed.chars().count() > MAX_PASTE_CHARS {
        return Err(bad_request(
            "pasted text exceeds 8,000 characters; paste a smaller batch",
        ));
    }

    let month_view = MonthViewState::extract().await?;
    let triage_state = TriageState::extract().await?;
    let portfolio = PortfolioState::extract().await?;
    let today = home_today();
    let scrubbed = budget_app_services::strip_sensitive_account_info(trimmed);
    let instruction = format!(
        "Extract ALL pending transactions from the following pasted bank table or order email:\n\n{scrubbed}"
    );

    let ctx = load_assistant_context(user.id(), today, &month_view, &triage_state).await?;
    let (proposal, model_used) =
        run_assistant_proposer(&portfolio.advisor_mode, &instruction, &ctx).await?;

    let extracted: Vec<(NaiveDate, Money, String, Option<String>)> = match proposal.action {
        AssistantAction::CreateExpectedPlaceholders { items } => items
            .into_iter()
            .map(|it| (it.date, it.amount, it.description, it.comment))
            .collect(),
        AssistantAction::CreateExpectedPlaceholder {
            date,
            amount,
            description,
            comment,
            ..
        } => vec![(date, amount, description, comment)],
        AssistantAction::Clarify { question } => {
            return Ok(PastePendingResultDto {
                imported: 0,
                skipped_duplicates: 0,
                model_used,
                note: Some(question),
            });
        }
        _ => {
            return Ok(PastePendingResultDto {
                imported: 0,
                skipped_duplicates: 0,
                model_used,
                note: Some(
                    "Could not extract pending transactions from that text. Paste the bank's Pending table or order email directly.".to_owned(),
                ),
            });
        }
    };

    let now = Utc::now();
    let mut existing_counts: HashMap<(MonthId, Money, String), usize> = HashMap::new();
    let mut loaded_months: HashSet<MonthId> = HashSet::new();
    let mut to_save: Vec<Transaction> = Vec::with_capacity(extracted.len());
    let mut skipped_duplicates: usize = 0;

    for (parsed_date, amount, raw_desc, raw_comment) in extracted {
        let pos_amount = amount.round_to_cents();
        if !pos_amount.is_positive() {
            continue;
        }
        let desc = budget_app_services::strip_sensitive_account_info(raw_desc.trim());
        if desc.is_empty() {
            continue;
        }

        let month = resolve_open_month_for_write(
            user.id(),
            parsed_date,
            user.user().tracking_start_date,
            &month_view,
        )
        .await?;

        if loaded_months.insert(month.id) {
            let existing = month_view
                .transactions
                .list_for_month(month.id)
                .await
                .map_err(|e| dioxus::prelude::ServerFnError::ServerError {
                    message: e.to_string(),
                    code: 500,
                    details: None,
                })?;
            for t in existing {
                if t.status == TransactionStatus::Pending
                    || (t.status == TransactionStatus::Expected && !t.is_matched_placeholder())
                {
                    let key = (month.id, t.amount, normalize_merchant_key(&t.description));
                    *existing_counts.entry(key).or_insert(0) += 1;
                }
            }
        }

        let dedup_key = (month.id, -pos_amount, normalize_merchant_key(&desc));
        if consume_existing_pending_dup(&mut existing_counts, &dedup_key) {
            skipped_duplicates += 1;
            continue;
        }

        let clean_comment = raw_comment
            .map(|c| {
                budget_app_services::strip_sensitive_account_info(c.trim())
                    .chars()
                    .take(200)
                    .collect::<String>()
            })
            .filter(|c| !c.is_empty());

        to_save.push(Transaction {
            id: TransactionId::generate(),
            user_id: user.id(),
            month_id: month.id,
            // Deliberately uncategorized so the row lands in the /pending Triage Inbox!
            category_id: None,
            account_id: None,
            date: parsed_date,
            amount: -pos_amount,
            description: desc,
            source: TransactionSource::Manual,
            plaid_transaction_id: None,
            status: TransactionStatus::Pending,
            income_kind: None,
            is_rollover: false,
            is_fund_draw: false,
            is_carryover_correction: false,
            split_parent_id: None,
            held_label: None,
            local_name: None,
            matched_transaction_id: None,
            comment: clean_comment,
            is_transfer: false,
            plaid_category: None,
            created_at: now,
            updated_at: now,
        });
    }

    let imported = to_save.len();
    for txn in &to_save {
        month_view.transactions.save(txn, None).await.map_err(|e| {
            dioxus::prelude::ServerFnError::ServerError {
                message: e.to_string(),
                code: 500,
                details: None,
            }
        })?;
    }

    Ok(PastePendingResultDto {
        imported,
        skipped_duplicates,
        model_used,
        note: None,
    })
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
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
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

    // CSV / Local mode only: the open charge this closed row settles.
    let settles_pending_id = match request.settles_pending_id.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => {
            crate::services::data_source::require_ledger_csv_mode(
                user.id(),
                "Matching a closed charge to a pending charge",
            )
            .await?;
            Some(TransactionId::new(parse_uuid(raw, "settles_pending_id")?))
        }
        _ => None,
    };

    let input = TriageInput {
        transaction_id,
        category_id,
        comment: request.comment,
        treatment,
        settles_pending_id,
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

    // A triage that touches an already-rolled month posts its carryover correction
    // in the current month, so make sure that month exists (lazy, idempotent —
    // the same call the Ledger makes on load). Best-effort: when the month-view
    // state is not mounted (isolated tests), the service reports a clear error
    // only if a correction is actually needed.
    let now = chrono::Utc::now();
    if let Ok(month_view) = crate::server_state::MonthViewState::extract().await {
        month_view
            .lifecycle
            .ensure_current_month(user.id(), now)
            .await
            .map_err(|e| domain_error(&e))?;
    }

    let is_budgeted_income = matches!(input.treatment, Treatment::BudgetedIncome);
    let outcome = state
        .triage
        .triage(input, now)
        .await
        .map_err(|e| domain_error(&e))?;

    // When a payroll paycheck (`BudgetedIncome`) is triaged, non-fatally apply
    // any opted-in per-account 401(k)/payroll contribution estimations so
    // retirement holdings stay current without manual re-uploads.
    if is_budgeted_income
        && let (Ok(month_view), Ok(portfolio)) = (
            crate::server_state::MonthViewState::extract().await,
            crate::server_state::PortfolioState::extract().await,
        )
        && let Err(e) =
            crate::services::portfolio_payroll::apply_pending_payroll_contributions_for_user(
                user.id(),
                &month_view,
                &portfolio,
            )
            .await
    {
        tracing::warn!("payroll contribution estimation after paycheck triage failed: {e}");
    }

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
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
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
    let (inbox, funds, current_budget, open_charges) = tokio::try_join!(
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
        load_open_pending_for_csv_mode(user.id(), &triage),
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

    let learned_examples =
        collect_learned_merchant_examples(user.id(), &categories, &month_view).await;

    // Deterministic matches are the fallback for any closed row Gemini leaves
    // unmatched (and the only source under AI_MODE=mock).
    let deterministic_matches = suggest_matches_for_inbox(&inbox, &open_charges);
    let closed_ids: std::collections::HashSet<String> = inbox
        .iter()
        .filter(|p| !p.is_pending)
        .map(|p| p.id.to_string())
        .collect();
    let open_prompt: Vec<budget_infrastructure::TriagePromptOpenPending> = open_charges
        .iter()
        .map(|t| budget_infrastructure::TriagePromptOpenPending {
            id: t.id.to_string(),
            date: t.date.to_string(),
            amount: t.amount,
            // Never send account/card digits off-host.
            description: budget_app_services::strip_sensitive_account_info(&t.description),
        })
        .collect();

    let (batch, model_used) = run_triage_suggester(
        &portfolio.advisor_mode,
        inbox,
        categories,
        funds,
        &learned_examples,
        open_prompt,
    )
    .await?;

    let matches =
        merge_pending_matches(&batch.pending_matches, &deterministic_matches, &closed_ids);
    Ok(AutoFillTriageResultDto {
        suggestions: batch
            .suggestions
            .into_iter()
            .map(|sug| {
                let matched_id = matches.get(&sug.transaction_id).cloned();
                let mut dto = suggestion_to_dto(sug);
                dto.matched_pending_id = matched_id;
                dto
            })
            .collect(),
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

#[cfg(feature = "server")]
fn internal_error(e: &budget_domain::RepositoryError) -> dioxus::prelude::ServerFnError {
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

/// Collect up to 60 user-confirmed / manually-corrected merchant examples from
/// the user's recent months (most recent `updated_at` wins so manual edits on
/// `/budget` immediately override prior AI mistakes). Non-fatal: returns empty
/// on transient read failure so auto-fill still works.
#[cfg(feature = "server")]
pub(crate) async fn collect_learned_merchant_examples(
    user_id: budget_domain::ids::UserId,
    active_categories: &[budget_domain::Category],
    month_view: &crate::server_state::MonthViewState,
) -> Vec<budget_infrastructure::TriageLearnedExample> {
    use std::collections::HashMap;

    const MAX_MONTHS_LOOKBACK: usize = 6;
    const MAX_LEARNED_EXAMPLES: usize = 60;

    let Ok(mut months) = month_view.months.list_for_user(user_id).await else {
        return Vec::new();
    };
    months.sort_by_key(|b| std::cmp::Reverse((b.year, b.month)));
    months.truncate(MAX_MONTHS_LOOKBACK);

    // Fetch recent months concurrently (ARCH-PARALLEL-INDEPENDENT-1).
    let futs = months
        .iter()
        .map(|m| month_view.transactions.list_for_month(m.id));
    let Ok(per_month) = futures::future::try_join_all(futs).await else {
        return Vec::new();
    };
    let all_txns: Vec<budget_domain::Transaction> = per_month.into_iter().flatten().collect();

    let active_cat_names: HashMap<budget_domain::ids::CategoryId, String> = active_categories
        .iter()
        .map(|c| (c.id, c.name.clone()))
        .collect();
    extract_learned_examples(&all_txns, &active_cat_names, MAX_LEARNED_EXAMPLES)
}

/// Pure extractor turning settled, triaged transactions into deduplicated
/// [`budget_infrastructure::TriageLearnedExample`] rows (newest `updated_at`
/// wins per normalized merchant key so manual category edits take precedence).
#[cfg(feature = "server")]
pub(crate) fn extract_learned_examples(
    txns: &[budget_domain::Transaction],
    active_cat_names: &std::collections::HashMap<budget_domain::ids::CategoryId, String>,
    max_examples: usize,
) -> Vec<budget_infrastructure::TriageLearnedExample> {
    use std::collections::HashSet;

    use budget_domain::enums::{IncomeKind, TransactionStatus};
    use budget_infrastructure::{TriageLearnedExample, normalize_merchant_key};

    let mut settled: Vec<&budget_domain::Transaction> = txns
        .iter()
        .filter(|t| {
            t.status == TransactionStatus::Settled
                && !t.is_carryover()
                && !t.description.starts_with("Opening ")
        })
        .collect();
    // Most recently updated first so manual inline edits on /budget always win.
    settled.sort_by_key(|b| std::cmp::Reverse((b.updated_at, b.date)));

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for t in settled {
        if out.len() >= max_examples {
            break;
        }
        let scrubbed = budget_app_services::strip_sensitive_account_info(&t.description);
        let key = normalize_merchant_key(&scrubbed);
        if key.is_empty() || seen_keys.contains(&key) {
            continue;
        }
        let example = if t.is_transfer {
            Some(TriageLearnedExample {
                description: scrubbed,
                category_id: None,
                category_name: None,
                treatment: "transfer".to_owned(),
            })
        } else if let Some(kind) = t.income_kind {
            let treatment = match kind {
                IncomeKind::Budgeted => "budgeted_income",
                IncomeKind::New => "count_as_income",
            };
            Some(TriageLearnedExample {
                description: scrubbed,
                category_id: None,
                category_name: None,
                treatment: treatment.to_owned(),
            })
        } else if let Some(cat_id) = t.category_id
            && let Some(cat_name) = active_cat_names.get(&cat_id)
        {
            Some(TriageLearnedExample {
                description: scrubbed,
                category_id: Some(cat_id.to_string()),
                category_name: Some(cat_name.clone()),
                treatment: "pay_directly".to_owned(),
            })
        } else {
            None
        };
        if let Some(ex) = example {
            seen_keys.insert(key);
            out.push(ex);
        }
    }
    out
}

/// Scrub pending descriptions and run either the offline heuristic or live
/// Gemini triage suggester, returning validated suggestions + model id.
#[cfg(feature = "server")]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
async fn run_triage_suggester(
    advisor_mode: &crate::server_state::PortfolioAdvisorMode,
    inbox: Vec<budget_app_services::PendingTransaction>,
    categories: Vec<budget_domain::Category>,
    funds: Vec<budget_domain::Fund>,
    learned_examples: &[budget_infrastructure::TriageLearnedExample],
    open_pending: Vec<budget_infrastructure::TriagePromptOpenPending>,
) -> Result<(budget_infrastructure::TriageSuggestionBatch, String), dioxus::prelude::ServerFnError>
{
    use std::sync::Arc;

    use budget_domain::FundKind;
    use budget_domain::enums::CategoryGrp;
    use budget_infrastructure::{
        GeminiTriageSuggester, TriagePromptCategory, TriagePromptFund, TriagePromptRow,
        suggest_triage_heuristic_with_history,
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
            budget_infrastructure::TriageSuggestionBatch {
                suggestions: suggest_triage_heuristic_with_history(
                    &prompt_rows,
                    &prompt_cats,
                    &prompt_funds,
                    learned_examples,
                ),
                // The deterministic matcher supplies matches in mock mode.
                pending_matches: Vec::new(),
            },
            "mock-heuristic".to_owned(),
        )),
        PortfolioAdvisorMode::Real { vault } => {
            let allowed = allowed_model_ids();
            let override_env = std::env::var("GEMINI_TRIAGE_MODEL_ID").ok();
            let candidates = resolve_triage_model_candidates(&allowed, override_env.as_deref());
            if candidates.is_empty() {
                return Err(dioxus::prelude::ServerFnError::ServerError {
                    message: "no Gemini model configured in GEMINI_MODEL_IDS".to_owned(),
                    code: 503,
                    details: None,
                });
            }
            let mut last_err: Option<budget_domain::portfolio::AdvisorError> = None;
            for model_id in candidates {
                let suggester = GeminiTriageSuggester::new(Arc::clone(vault), model_id.clone());
                match suggester
                    .suggest_with_pending(
                        &prompt_rows,
                        &prompt_cats,
                        &prompt_funds,
                        learned_examples,
                        &open_pending,
                    )
                    .await
                {
                    Ok(out) => return Ok((out, model_id)),
                    Err(
                        e @ (budget_domain::portfolio::AdvisorError::Unavailable(_)
                        | budget_domain::portfolio::AdvisorError::RateLimited(_)),
                    ) => {
                        tracing::warn!(model = %model_id, error = %e, "gemini triage model unavailable; trying next fallback");
                        last_err = Some(e);
                    }
                    Err(e) => {
                        return Err(dioxus::prelude::ServerFnError::ServerError {
                            message: e.to_string(),
                            code: 500,
                            details: None,
                        });
                    }
                }
            }
            let (code, message) = match last_err {
                Some(budget_domain::portfolio::AdvisorError::RateLimited(_)) => (
                    429,
                    "Gemini is temporarily rate-limited across configured models. Please try again in a few seconds.".to_owned(),
                ),
                Some(e) => (
                    503,
                    format!(
                        "Gemini is temporarily unavailable across configured models ({e}). Please try again in a few seconds."
                    ),
                ),
                None => (
                    503,
                    "no Gemini model configured in GEMINI_MODEL_IDS".to_owned(),
                ),
            };
            Err(dioxus::prelude::ServerFnError::ServerError {
                message,
                code,
                details: None,
            })
        }
    }
}

/// Resolve the ordered list of Gemini model candidates (primary + fallbacks)
/// so a transient 503/429 on the lite model transparently falls back to the
/// next configured allow-listed model.
#[cfg(feature = "server")]
pub(crate) fn resolve_triage_model_candidates(
    allowed: &[String],
    override_env: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(primary) = resolve_triage_model_id(allowed, override_env) {
        out.push(primary);
    }
    // Prefer faster/lighter fallbacks next (reverse of allow-list when ordered
    // strongest-first, keeping deduplicated order).
    for m in allowed.iter().rev() {
        if !out.iter().any(|existing| existing == m) {
            out.push(m.clone());
        }
    }
    out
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
        matched_pending_id: None,
    }
}

/// Open pending charges for the CSV / Local-mode matcher; empty in Ledger Plaid
/// mode (Plaid's `drop_superseded_pending` settles pending charges itself).
#[cfg(feature = "server")]
async fn load_open_pending_for_csv_mode(
    user_id: budget_domain::ids::UserId,
    state: &crate::server_state::TriageState,
) -> Result<Vec<budget_domain::Transaction>, dioxus::prelude::ServerFnError> {
    let modes = crate::services::data_source::load_modes(user_id).await?;
    if !modes.ledger_csv_workarounds_allowed() {
        return Ok(Vec::new());
    }
    state
        .triage
        .open_pending_charges(user_id)
        .await
        .map_err(|e| domain_error(&e))
}

/// Deterministic closed-row -> open-charge suggestions for the inbox (rows that
/// are themselves pending never settle anything).
#[cfg(feature = "server")]
pub(crate) fn suggest_matches_for_inbox(
    inbox: &[budget_app_services::PendingTransaction],
    open_charges: &[budget_domain::Transaction],
) -> std::collections::HashMap<budget_domain::ids::TransactionId, budget_domain::ids::TransactionId>
{
    use budget_app_services::triage::pending_match::{MatchCandidate, suggest_pending_matches};

    if open_charges.is_empty() {
        return std::collections::HashMap::new();
    }
    let closed: Vec<MatchCandidate> = inbox
        .iter()
        .filter(|p| !p.is_pending)
        .map(MatchCandidate::from)
        .collect();
    let open: Vec<MatchCandidate> = open_charges.iter().map(MatchCandidate::from).collect();
    suggest_pending_matches(&closed, &open)
}

/// Merge Gemini's validated matches with the deterministic ones: Gemini wins for
/// the rows it matched, the deterministic matcher fills the rest, only closed rows
/// are kept, and no open charge is ever claimed twice.
#[cfg(feature = "server")]
pub(crate) fn merge_pending_matches(
    gemini: &[budget_infrastructure::TriagePendingMatch],
    deterministic: &std::collections::HashMap<
        budget_domain::ids::TransactionId,
        budget_domain::ids::TransactionId,
    >,
    closed_ids: &std::collections::HashSet<String>,
) -> std::collections::HashMap<String, String> {
    use std::collections::{HashMap, HashSet};

    let mut out: HashMap<String, String> = HashMap::new();
    let mut used_open: HashSet<String> = HashSet::new();
    for m in gemini {
        if closed_ids.contains(&m.transaction_id)
            && !out.contains_key(&m.transaction_id)
            && used_open.insert(m.matched_pending_id.clone())
        {
            out.insert(m.transaction_id.clone(), m.matched_pending_id.clone());
        }
    }
    let mut fallback: Vec<(String, String)> = deterministic
        .iter()
        .map(|(c, o)| (c.to_string(), o.to_string()))
        .collect();
    fallback.sort();
    for (closed, open) in fallback {
        if closed_ids.contains(&closed)
            && !out.contains_key(&closed)
            && used_open.insert(open.clone())
        {
            out.insert(closed, open);
        }
    }
    out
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
    fn resolve_triage_model_candidates_orders_primary_then_fallbacks_without_duplicates() {
        let allowed = vec![
            "gemini-4-hydrogen".to_owned(),
            "gemini-3.8-flash".to_owned(),
            "gemini-3.5-flash-lite".to_owned(),
        ];
        assert_eq!(
            resolve_triage_model_candidates(&allowed, None),
            vec![
                "gemini-3.5-flash-lite".to_owned(),
                "gemini-3.8-flash".to_owned(),
                "gemini-4-hydrogen".to_owned(),
            ]
        );
        assert_eq!(
            resolve_triage_model_candidates(&allowed, Some("gemini-3.8-flash")),
            vec![
                "gemini-3.8-flash".to_owned(),
                "gemini-3.5-flash-lite".to_owned(),
                "gemini-4-hydrogen".to_owned(),
            ]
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

    #[test]
    fn merge_pending_matches_prefers_gemini_then_fills_from_deterministic_one_to_one() {
        use std::collections::{HashMap, HashSet};

        use budget_domain::ids::TransactionId;
        use budget_infrastructure::TriagePendingMatch;

        let (c1, c2, c3) = (
            TransactionId::generate(),
            TransactionId::generate(),
            TransactionId::generate(),
        );
        let (p1, p2) = (TransactionId::generate(), TransactionId::generate());
        let closed: HashSet<String> = [c1, c2].iter().map(ToString::to_string).collect();
        let gemini = vec![
            TriagePendingMatch {
                transaction_id: c1.to_string(),
                matched_pending_id: p2.to_string(),
            },
            // c3 is a pending row itself: never allowed to settle anything.
            TriagePendingMatch {
                transaction_id: c3.to_string(),
                matched_pending_id: p1.to_string(),
            },
        ];
        let mut deterministic = HashMap::new();
        deterministic.insert(c1, p1); // overridden by Gemini for c1
        deterministic.insert(c2, p2); // p2 already claimed by Gemini -> dropped

        let merged = merge_pending_matches(&gemini, &deterministic, &closed);
        assert_eq!(merged.get(&c1.to_string()), Some(&p2.to_string()));
        assert!(!merged.contains_key(&c2.to_string()));
        assert!(!merged.contains_key(&c3.to_string()));
    }

    #[test]
    fn extract_learned_examples_prefers_latest_manual_edit_for_same_merchant() {
        use std::collections::HashMap;

        use budget_domain::Transaction;
        use budget_domain::enums::{TransactionSource, TransactionStatus};
        use budget_domain::ids::{CategoryId, MonthId, TransactionId, UserId};
        use budget_domain::money::Money;
        use chrono::{Duration, NaiveDate, Utc};

        let user_id = UserId::generate();
        let month_id = MonthId::generate();
        let cat_other = CategoryId::generate();
        let cat_groceries = CategoryId::generate();

        let mut names = HashMap::new();
        names.insert(cat_other, "Other".to_owned());
        names.insert(cat_groceries, "Groceries".to_owned());

        let now = Utc::now();
        let older_ai = Transaction {
            id: TransactionId::generate(),
            user_id,
            month_id,
            account_id: None,
            category_id: Some(cat_other),
            date: NaiveDate::from_ymd_opt(2026, 12, 2).unwrap_or_default(),
            description: "SHOPRITEGREATERMORRIST S1 1234".to_owned(),
            amount: Money::from_minor(-4_250),
            status: TransactionStatus::Settled,
            source: TransactionSource::Manual,
            is_transfer: false,
            is_rollover: false,
            is_fund_draw: false,
            is_carryover_correction: false,
            split_parent_id: None,
            held_label: None,
            local_name: None,
            income_kind: None,
            plaid_transaction_id: None,
            matched_transaction_id: None,
            plaid_category: None,
            comment: None,
            created_at: now - Duration::hours(5),
            updated_at: now - Duration::hours(5),
        };

        let mut manual_correction = older_ai.clone();
        manual_correction.id = TransactionId::generate();
        manual_correction.category_id = Some(cat_groceries);
        manual_correction.description = "SHOPRITEGREATERMORRIST S1 9876".to_owned();
        manual_correction.updated_at = now;

        let examples = extract_learned_examples(&[older_ai, manual_correction], &names, 20);
        assert_eq!(
            examples.len(),
            1,
            "same normalized merchant must deduplicate to one learned rule"
        );
        assert_eq!(examples[0].category_name.as_deref(), Some("Groceries"));
        assert_eq!(
            examples[0].category_id.as_deref(),
            Some(cat_groceries.to_string().as_str())
        );
    }
}
