//! Morgan Stanley & brokerage portfolio intake server functions
//! (`BUDGET-AUTH-GATE-1`, `BUDGET-MONEY-1`, `ARCH-API-DTOS-1`,
//! `ARCH-BOUNDARY-VALIDATION-1`, `ARCH-PARALLEL-INDEPENDENT-1`).
//!
//! Two-step **Propose -> 1-click Confirm** flows:
//! 1. **Replace Account Baseline:** [`propose_account_baseline`] parses pasted
//!    CSV / Morgan Stanley web tables / PDF text, mechanically strips account
//!    numbers, diffs against the account's current holdings (highlighting added,
//!    updated, removed positions, preserved DRIP toggles, and optional cash
//!    sweep balance), and never mutates DB until the user confirms.
//! 2. **Paste Trade / Transfer Confirmation Email:** [`propose_trade_confirmation`]
//!    scrubs sensitive account/card/SSN info BEFORE Gemini (or offline heuristic
//!    under `AI_MODE=mock`) extracts exact share & cash deltas;
//!    [`apply_trade_confirmation`] re-validates every ticker and exact `Decimal`
//!    and applies the reconciled update while preserving existing DRIP toggles.

use std::collections::BTreeMap;
use std::str::FromStr;

use dioxus::prelude::*;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::services::portfolio_review::UploadedPositionDto;

/// One holding diff row shown in the Replace Account Baseline preview table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineDiffRowDto {
    /// Uppercase equity/ETF/fund ticker.
    pub ticker: String,
    /// `"added"`, `"updated"`, `"unchanged"`, or `"removed"`.
    pub status: String,
    /// Prior share count (`None` if newly added).
    pub old_shares: Option<String>,
    /// Proposed new share count (`None` if removed).
    pub new_shares: Option<String>,
    /// Proposed cost basis (`None` if absent).
    pub new_cost_basis: Option<String>,
    /// `true` when an existing `drip_enabled` toggle will be preserved.
    pub drip_preserved: bool,
}

/// Read-only proposal returned by [`propose_account_baseline`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineProposalDto {
    /// Sanitized target account label.
    pub account_label: String,
    /// Account type string (`"investment"`, etc.).
    pub account_type: String,
    /// Side-by-side diff rows for human review.
    pub rows: Vec<BaselineDiffRowDto>,
    /// Final holdings list ready to submit to `upload_account_positions`.
    pub positions_to_upload: Vec<UploadedPositionDto>,
    /// Optional cash/money-market balance extracted from the paste.
    pub proposed_cash_balance: Option<String>,
    /// Current persisted cash balance for this account (if any).
    pub current_cash_balance: Option<String>,
    /// Skipped non-equity/footer rows.
    pub skipped_rows: u32,
    /// Human summary line.
    pub summary: String,
}

/// One proposed share/cash delta action returned by [`propose_trade_confirmation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TradeActionPreviewDto {
    /// `"buy"`, `"sell"`, `"drip_reinvest"`, `"deposit"`, `"withdrawal"`, or `"dividend_cash"`.
    pub kind: String,
    /// Optional uppercase ticker.
    pub ticker: Option<String>,
    /// Current held shares before this trade (`None` if cash-only or new ticker).
    pub old_shares: Option<String>,
    /// Signed share delta as exact decimal string.
    pub shares_delta: Option<String>,
    /// Computed resulting shares after applying delta (`"0"` means position sold off).
    pub new_shares: Option<String>,
    /// Optional cost-basis delta in USD.
    pub cost_basis_delta: Option<String>,
    /// Optional signed cash balance delta in USD.
    pub cash_delta: Option<String>,
    /// Human explanation.
    pub note: String,
}

/// Read-only proposal returned by [`propose_trade_confirmation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TradeProposalDto {
    /// Sanitized target account label.
    pub account_label: String,
    /// Target account type.
    pub account_type: String,
    /// Plain-English summary.
    pub summary: String,
    /// Model id used (`"mock-heuristic"` under `AI_MODE=mock`).
    pub model_used: String,
    /// Current account cash balance before applying cash deltas (if any).
    pub current_cash_balance: Option<String>,
    /// Proposed post-trade cash balance (if any cash deltas were parsed).
    pub proposed_cash_balance: Option<String>,
    /// Structured trade & cash actions for review.
    pub actions: Vec<TradeActionPreviewDto>,
    /// Any warnings or ambiguities for the user.
    pub warnings: Vec<String>,
}

/// One brokerage CSV file submitted in a multi-file batch upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadedPortfolioCsvDto {
    /// Original filename (used for institution & 3–5 digit mask auto-detection).
    pub filename: String,
    /// Raw UTF-8 CSV content.
    pub content: String,
    /// Fallback account type string (e.g. `"investment"`).
    pub account_type: String,
}

/// Summary of a multi-file, multi-bank brokerage CSV batch upload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortfolioBatchUploadResultDto {
    /// Number of CSV files parsed and persisted successfully.
    pub files_processed: usize,
    /// Distinct account labels updated across all uploaded files.
    pub accounts_updated: Vec<String>,
    /// Total number of holdings persisted across all updated accounts.
    pub total_holdings: usize,
    /// Per-file errors (including scrubbed column diagnostics if a file failed to parse).
    pub errors: Vec<String>,
}

/// Confirmation outcome returned by [`apply_trade_confirmation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyTradeResultDto {
    /// Human confirmation summary.
    pub message: String,
    /// Number of positions in this account after applying the trade.
    pub positions_count: u32,
    /// Whether the account's cash balance was updated.
    pub cash_updated: bool,
}

/// Pure baseline diff helper (unit-tested directly, `ORCH-NEW-PATH-TESTS-1`).
#[must_use]
pub fn compute_baseline_diff(
    existing: &[(String, Decimal, bool)],
    incoming: &[UploadedPositionDto],
) -> Vec<BaselineDiffRowDto> {
    let mut existing_map: BTreeMap<String, (Decimal, bool)> = BTreeMap::new();
    for (ticker, shares, drip) in existing {
        existing_map.insert(ticker.clone(), (*shares, *drip));
    }

    let mut rows = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    for inc in incoming {
        seen.insert(inc.ticker.clone());
        let inc_dec = Decimal::from_str(inc.shares.trim()).unwrap_or(Decimal::ZERO);
        if let Some((old_shares, old_drip)) = existing_map.get(&inc.ticker) {
            let status = if old_shares.normalize() == inc_dec.normalize() {
                "unchanged"
            } else {
                "updated"
            };
            rows.push(BaselineDiffRowDto {
                ticker: inc.ticker.clone(),
                status: status.to_owned(),
                old_shares: Some(old_shares.normalize().to_string()),
                new_shares: Some(inc.shares.clone()),
                new_cost_basis: inc.cost_basis.clone(),
                drip_preserved: *old_drip,
            });
        } else {
            rows.push(BaselineDiffRowDto {
                ticker: inc.ticker.clone(),
                status: "added".to_owned(),
                old_shares: None,
                new_shares: Some(inc.shares.clone()),
                new_cost_basis: inc.cost_basis.clone(),
                drip_preserved: false,
            });
        }
    }

    for (ticker, (old_shares, _)) in existing_map {
        if !seen.contains(&ticker) {
            rows.push(BaselineDiffRowDto {
                ticker,
                status: "removed".to_owned(),
                old_shares: Some(old_shares.normalize().to_string()),
                new_shares: None,
                new_cost_basis: None,
                drip_preserved: false,
            });
        }
    }

    rows
}

/// Reconcile one or more brokerage CSVs across multiple accounts and multiple
/// banks in a single server call (`BUDGET-AUTH-GATE-1`,
/// `ARCH-BOUNDARY-VALIDATION-1`).
///
/// Handles both multi-file uploads (e.g. Fidelity + Charles Schwab + Morgan
/// Stanley in one selection) AND multi-account CSVs (multiple `Account Name`
/// groups inside a single file). Preserves existing per-position DRIP flags and
/// bumps `last_applied_paycheck_date` on each updated account so 401(k) payroll
/// estimation never double-counts.
///
/// # Errors
/// 401 without session; 400 if `files` is empty; 500 on unexpected DB errors.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn upload_portfolio_csv_batch(
    files: Vec<UploadedPortfolioCsvDto>,
) -> Result<PortfolioBatchUploadResultDto, ServerFnError> {
    use budget_domain::enums::AccountType;
    use budget_domain::money::Money;
    use budget_domain::portfolio::{CashBalance, Ticker, UploadedPosition};
    use chrono::Utc;

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;
    use crate::services::portfolio_csv::{
        describe_unparsed_csv, parse_brokerage_csv, sanitize_account_label,
    };

    let user = require_authed_user().await?;
    if files.is_empty() {
        return Err(bad_request("select at least one brokerage CSV file"));
    }

    let state = PortfolioState::extract().await?;
    let now = Utc::now();
    let today = now.date_naive();
    // Accounts Plaid owns while Portfolio Plaid mode is ON are never overwritten.
    let plaid_owned = crate::services::portfolio_payroll::effective_api_managed_labels(
        state.settings_db.as_deref(),
        user.id(),
    )
    .await
    .map_err(internal_error)?;

    let mut files_processed = 0usize;
    let mut accounts_updated: Vec<String> = Vec::new();
    let mut total_holdings = 0usize;
    let mut errors: Vec<String> = Vec::new();

    for file in files {
        let trimmed = file.content.trim();
        if trimmed.is_empty() {
            errors.push(format!("{}: empty file", file.filename));
            continue;
        }

        let (inst, mask) =
            budget_domain::account::detect_institution_and_mask(&file.filename, trimmed);
        let detected_label =
            budget_domain::account::format_institution_mask_label(inst.as_deref(), mask.as_deref());
        let fallback_label = detected_label.clone().unwrap_or_else(|| {
            let stem = file
                .filename
                .rsplit_once('.')
                .map_or(file.filename.as_str(), |(s, _)| s)
                .replace(['_', '-'], " ");
            let clean = sanitize_account_label(&stem);
            if clean.is_empty() {
                "Investment Account".to_owned()
            } else {
                clean
            }
        });

        let groups = parse_brokerage_csv(trimmed, &fallback_label, &file.account_type);
        if groups.is_empty() {
            let hint = describe_unparsed_csv(trimmed);
            errors.push(format!(
                "{}: could not parse any equity holdings ({hint})",
                file.filename
            ));
            continue;
        }

        let multi_group = groups.len() > 1;
        let mut file_any_ok = false;

        for group in groups {
            // Build a clear, collision-free label combining detected bank + mask
            // with any distinct per-account name from inside the CSV.
            let final_label = if !multi_group {
                if let Some(ref det) = detected_label {
                    if group.account_label == *det || group.account_label.contains("••••") {
                        group.account_label.clone()
                    } else {
                        format!("{det} — {}", group.account_label)
                    }
                } else {
                    group.account_label.clone()
                }
            } else if let Some(ref bank) = inst {
                if group
                    .account_label
                    .to_ascii_lowercase()
                    .contains(&bank.to_ascii_lowercase())
                {
                    group.account_label.clone()
                } else {
                    format!("{bank} — {}", group.account_label)
                }
            } else {
                group.account_label.clone()
            };

            let account_type = match group.account_type.trim().to_ascii_lowercase().as_str() {
                "checking" => AccountType::Checking,
                "savings" => AccountType::Savings,
                "credit" => AccountType::Credit,
                "other" => AccountType::Other,
                _ => AccountType::Investment,
            };

            let mut domain_positions = Vec::with_capacity(group.positions.len());
            let mut row_err = false;
            for row in &group.positions {
                let ticker = match Ticker::try_new(&row.ticker) {
                    Ok(t) => t,
                    Err(e) => {
                        errors.push(format!(
                            "{} ({}): invalid ticker: {e}",
                            file.filename, row.ticker
                        ));
                        row_err = true;
                        break;
                    }
                };
                let shares = match Decimal::from_str(row.shares.trim()) {
                    Ok(s) if s > Decimal::ZERO => s,
                    _ => {
                        errors.push(format!(
                            "{} ({}): invalid shares '{}'",
                            file.filename, row.ticker, row.shares
                        ));
                        row_err = true;
                        break;
                    }
                };
                let cost_basis = match row.cost_basis.as_deref() {
                    Some(cb) if !cb.trim().is_empty() => match Decimal::from_str(cb.trim()) {
                        Ok(d) => Some(Money::from_decimal(d).round_to_cents()),
                        Err(_) => None,
                    },
                    _ => None,
                };
                domain_positions.push(UploadedPosition {
                    ticker,
                    shares,
                    cost_basis,
                });
            }

            if row_err || domain_positions.is_empty() {
                continue;
            }
            if plaid_owned.contains(&final_label) {
                errors.push(
                    crate::services::portfolio_payroll::plaid_owned_account_message(&final_label),
                );
                continue;
            }

            match state
                .position_source
                .upsert_account(
                    user.id(),
                    &final_label,
                    account_type,
                    &domain_positions,
                    now,
                )
                .await
            {
                Ok(()) => {
                    if let Some(db) = state.settings_db.as_deref() {
                        crate::services::portfolio_payroll::mark_account_baseline_synced(
                            db,
                            user.id(),
                            &final_label,
                            today,
                        )
                        .await;
                        crate::services::portfolio_review::save_position_fallback_prices(
                            db,
                            state.market.as_ref(),
                            user.id(),
                            &final_label,
                            &group.positions,
                        )
                        .await;
                    }
                    if let Some(cash_str) = group.cash_balance
                        && let Ok(cash_dec) = Decimal::from_str(cash_str.trim())
                    {
                        let balance = CashBalance {
                            account_label: final_label.clone(),
                            balance: Money::from_decimal(cash_dec).round_to_cents(),
                            reserved: false,
                        };
                        let _ = state.balance_source.upsert(user.id(), &balance).await;
                    }
                    total_holdings += domain_positions.len();
                    if !accounts_updated.contains(&final_label) {
                        accounts_updated.push(final_label);
                    }
                    file_any_ok = true;
                }
                Err(e) => {
                    errors.push(format!(
                        "{} ({final_label}): upsert failed ({e})",
                        file.filename
                    ));
                }
            }
        }

        if file_any_ok {
            files_processed += 1;
        }
    }

    Ok(PortfolioBatchUploadResultDto {
        files_processed,
        accounts_updated,
        total_holdings,
        errors,
    })
}

/// Preview replacing ONE account's baseline holdings (read-only; never mutates
/// DB) (`BUDGET-AUTH-GATE-1`, `ARCH-PARALLEL-INDEPENDENT-1`).
///
/// # Errors
/// 401 without session; 400 on blank input or unparseable holdings; 500 on DB error.
#[allow(clippy::unused_async)]
#[server]
pub async fn propose_account_baseline(
    account_label: String,
    account_type: String,
    raw_text: String,
) -> Result<BaselineProposalDto, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;
    use crate::services::portfolio_csv::{parse_brokerage_csv, sanitize_account_label};

    let user = require_authed_user().await?;
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return Err(bad_request(
            "paste a holdings CSV or Morgan Stanley table first",
        ));
    }
    let fallback_label = sanitize_account_label(&account_label);
    let groups = parse_brokerage_csv(trimmed, &fallback_label, &account_type);
    let Some(group) = groups.into_iter().next() else {
        let hint = crate::services::portfolio_csv::describe_unparsed_csv(trimmed);
        return Err(bad_request(&format!(
            "could not parse any equity holdings ({hint})"
        )));
    };
    if group.account_label.trim().is_empty() {
        return Err(bad_request("enter an account label (e.g. Morgan Stanley)"));
    }

    let state = PortfolioState::extract().await?;
    let (all_positions, all_balances) = tokio::try_join!(
        state.position_source.positions_for_user(user.id()),
        state.balance_source.balances_for_user(user.id()),
    )
    .map_err(|e| internal_error(e.to_string()))?;

    let existing_for_acct: Vec<(String, Decimal, bool)> = all_positions
        .iter()
        .filter(|p| p.account_label == group.account_label)
        .map(|p| (p.ticker.as_str().to_owned(), p.shares, p.drip_enabled))
        .collect();

    let current_cash_balance = all_balances
        .iter()
        .find(|b| b.account_label == group.account_label)
        .map(|b| b.balance.as_decimal().normalize().to_string());

    let diff_rows = compute_baseline_diff(&existing_for_acct, &group.positions);
    let added = diff_rows.iter().filter(|r| r.status == "added").count();
    let updated = diff_rows.iter().filter(|r| r.status == "updated").count();
    let removed = diff_rows.iter().filter(|r| r.status == "removed").count();
    let drip_kept = diff_rows.iter().filter(|r| r.drip_preserved).count();

    let summary = format!(
        "{}: {} added, {} updated, {} removed ({} DRIP toggle(s) preserved).",
        group.account_label, added, updated, removed, drip_kept
    );

    Ok(BaselineProposalDto {
        account_label: group.account_label,
        account_type: group.account_type,
        rows: diff_rows,
        positions_to_upload: group.positions,
        proposed_cash_balance: group.cash_balance,
        current_cash_balance,
        skipped_rows: u32::try_from(group.skipped_rows).unwrap_or(u32::MAX),
        summary,
    })
}

/// Parse a pasted brokerage trade, DRIP, or cash transfer confirmation email
/// into exact post-trade share/cash deltas without mutating DB
/// (`BUDGET-AUTH-GATE-1`, `BUDGET-MONEY-1`, `ARCH-PARALLEL-INDEPENDENT-1`).
///
/// # Errors
/// 401 without session; 400 on blank/oversized input; 429/503/500 on AI or DB failure.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn propose_trade_confirmation(
    account_label: String,
    account_type: String,
    raw_text: String,
) -> Result<TradeProposalDto, ServerFnError> {
    use std::sync::Arc;

    use budget_infrastructure::{GeminiTradeIntake, parse_trade_confirmation_heuristic};

    use crate::server_state::{PortfolioAdvisorMode, PortfolioState};
    use crate::services::gate::require_authed_user;
    use crate::services::portfolio_csv::sanitize_account_label;
    use crate::services::portfolio_review::allowed_model_ids;
    use crate::services::triage::resolve_triage_model_id;

    let user = require_authed_user().await?;
    let clean_label = sanitize_account_label(&account_label);
    if clean_label.is_empty() {
        return Err(bad_request("enter an account label (e.g. Morgan Stanley)"));
    }
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return Err(bad_request(
            "paste a trade or transfer confirmation email first",
        ));
    }
    if trimmed.chars().count() > 8000 {
        return Err(bad_request(
            "confirmation text must be 8,000 characters or fewer",
        ));
    }

    let state = PortfolioState::extract().await?;
    let (all_positions, all_balances) = tokio::try_join!(
        state.position_source.positions_for_user(user.id()),
        state.balance_source.balances_for_user(user.id()),
    )
    .map_err(|e| internal_error(e.to_string()))?;

    let mut shares_by_ticker: BTreeMap<String, Decimal> = BTreeMap::new();
    for p in all_positions
        .iter()
        .filter(|p| p.account_label == clean_label)
    {
        shares_by_ticker.insert(p.ticker.as_str().to_owned(), p.shares);
    }
    let existing_tickers: Vec<String> = shares_by_ticker.keys().cloned().collect();
    let current_cash = all_balances
        .iter()
        .find(|b| b.account_label == clean_label)
        .map(|b| b.balance.as_decimal());

    // Mechanical PII scrub BEFORE any text reaches Gemini or heuristic parser.
    let scrubbed = budget_app_services::strip_sensitive_account_info(trimmed);

    let (parsed, model_used) = match &state.advisor_mode {
        PortfolioAdvisorMode::Mock => (
            parse_trade_confirmation_heuristic(&scrubbed),
            "mock-heuristic".to_owned(),
        ),
        PortfolioAdvisorMode::Real { vault } => {
            let allowed = allowed_model_ids();
            let override_env = std::env::var("GEMINI_TRIAGE_MODEL_ID").ok();
            let Some(model_id) = resolve_triage_model_id(&allowed, override_env.as_deref()) else {
                return Err(ServerFnError::ServerError {
                    message: "no Gemini model configured in GEMINI_MODEL_IDS".to_owned(),
                    code: 503,
                    details: None,
                });
            };
            let intake = GeminiTradeIntake::new(Arc::clone(vault), model_id.clone());
            let out = intake
                .parse(&clean_label, &scrubbed, &existing_tickers)
                .await
                .map_err(|e| {
                    let code = match e {
                        budget_domain::portfolio::AdvisorError::RateLimited(_) => 429,
                        budget_domain::portfolio::AdvisorError::Unavailable(_) => 503,
                        _ => 500,
                    };
                    ServerFnError::ServerError {
                        message: e.to_string(),
                        code,
                        details: None,
                    }
                })?;
            (out, model_id)
        }
    };

    let mut warnings = parsed.warnings;
    let mut running_shares = shares_by_ticker;
    let mut running_cash = current_cash;
    let mut cash_touched = false;
    let mut previews = Vec::with_capacity(parsed.actions.len());

    for act in parsed.actions {
        let (old_shares_str, new_shares_str) = if let (Some(sym), Some(delta)) =
            (act.ticker.as_ref(), act.shares_delta)
        {
            let before = running_shares.get(sym).copied().unwrap_or(Decimal::ZERO);
            let after = before + delta;
            if after < Decimal::ZERO {
                warnings.push(format!(
                    "Sell of {} shares of {sym} exceeds current held balance ({}); clamped to 0 on confirm.",
                    delta.abs().normalize(),
                    before.normalize()
                ));
            }
            let clamped = after.max(Decimal::ZERO);
            running_shares.insert(sym.clone(), clamped);
            (
                Some(before.normalize().to_string()),
                Some(clamped.normalize().to_string()),
            )
        } else {
            (None, None)
        };

        if let Some(cd) = act.cash_delta
            && cd != Decimal::ZERO
        {
            let base = running_cash.unwrap_or(Decimal::ZERO);
            running_cash = Some((base + cd).max(Decimal::ZERO));
            cash_touched = true;
        }

        previews.push(TradeActionPreviewDto {
            kind: act.kind.as_str().to_owned(),
            ticker: act.ticker,
            old_shares: old_shares_str,
            shares_delta: act.shares_delta.map(|d| d.normalize().to_string()),
            new_shares: new_shares_str,
            cost_basis_delta: act.cost_basis_delta.map(|d| d.normalize().to_string()),
            cash_delta: act.cash_delta.map(|d| d.normalize().to_string()),
            note: act.note,
        });
    }

    Ok(TradeProposalDto {
        account_label: clean_label,
        account_type: if account_type.trim().is_empty() {
            "investment".to_owned()
        } else {
            account_type.trim().to_owned()
        },
        summary: parsed.summary,
        model_used,
        current_cash_balance: current_cash.map(|c| c.normalize().to_string()),
        proposed_cash_balance: cash_touched
            .then(|| running_cash.map(|c| c.normalize().to_string()))
            .flatten(),
        actions: previews,
        warnings,
    })
}

/// Apply a user-confirmed trade / transfer confirmation proposal to the target
/// account, preserving `drip_enabled` on surviving positions and updating the
/// account's cash balance when applicable (`BUDGET-AUTH-GATE-1`,
/// `ARCH-BOUNDARY-VALIDATION-1`, `BUDGET-MONEY-1`).
///
/// # Errors
/// 401 without session; 400 on invalid ticker/decimal; 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn apply_trade_confirmation(
    account_label: String,
    account_type: String,
    actions: Vec<TradeActionPreviewDto>,
    proposed_cash_balance: Option<String>,
) -> Result<ApplyTradeResultDto, ServerFnError> {
    use budget_domain::enums::AccountType;
    use budget_domain::money::Money;
    use budget_domain::portfolio::{CashBalance, Ticker, UploadedPosition};

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;
    use crate::services::portfolio_csv::sanitize_account_label;

    let user = require_authed_user().await?;
    let clean_label = sanitize_account_label(&account_label);
    if clean_label.is_empty() {
        return Err(bad_request("account_label must not be empty"));
    }
    if actions.is_empty() {
        return Err(bad_request("no trade or cash actions to apply"));
    }
    let acct_ty = match account_type.trim() {
        "checking" => AccountType::Checking,
        "savings" => AccountType::Savings,
        "other" => AccountType::Other,
        _ => AccountType::Investment,
    };

    let state = PortfolioState::extract().await?;
    if crate::services::portfolio_payroll::effective_api_managed_labels(
        state.settings_db.as_deref(),
        user.id(),
    )
    .await
    .map_err(internal_error)?
    .contains(&clean_label)
    {
        return Err(ServerFnError::ServerError {
            message: crate::services::portfolio_payroll::plaid_owned_account_message(&clean_label),
            code: 409,
            details: None,
        });
    }
    let (all_positions, all_balances) = tokio::try_join!(
        state.position_source.positions_for_user(user.id()),
        state.balance_source.balances_for_user(user.id()),
    )
    .map_err(|e| internal_error(e.to_string()))?;

    // Start from current holdings in this account (ticker -> (shares, cost_basis)).
    let mut holdings: BTreeMap<String, (Decimal, Option<Decimal>)> = BTreeMap::new();
    for p in all_positions
        .iter()
        .filter(|p| p.account_label == clean_label)
    {
        holdings.insert(
            p.ticker.as_str().to_owned(),
            (p.shares, p.cost_basis.map(|m| m.as_decimal())),
        );
    }

    let mut equity_touched = false;
    for act in &actions {
        if let (Some(raw_ticker), Some(raw_delta)) =
            (act.ticker.as_ref(), act.shares_delta.as_ref())
        {
            let ticker = Ticker::try_new(raw_ticker).map_err(|e| bad_request(&e.to_string()))?;
            let delta = Decimal::from_str(raw_delta.trim())
                .map_err(|_| bad_request("invalid shares_delta decimal"))?;
            let cb_delta = act
                .cost_basis_delta
                .as_deref()
                .map(|s| Decimal::from_str(s.trim()))
                .transpose()
                .map_err(|_| bad_request("invalid cost_basis_delta decimal"))?;

            let sym = ticker.as_str().to_owned();
            let (cur_shares, cur_cb) = holdings.get(&sym).copied().unwrap_or((Decimal::ZERO, None));
            let next_shares = (cur_shares + delta).max(Decimal::ZERO);
            if next_shares == Decimal::ZERO {
                holdings.remove(&sym);
            } else {
                let next_cb = match (cur_cb, cb_delta) {
                    (Some(c), Some(d)) => Some((c + d).max(Decimal::ZERO)),
                    (None, Some(d)) if d >= Decimal::ZERO => Some(d),
                    (existing, None) => existing,
                    _ => cur_cb,
                };
                holdings.insert(sym, (next_shares, next_cb));
            }
            equity_touched = true;
        }
    }

    if equity_touched {
        let mut uploaded = Vec::with_capacity(holdings.len());
        for (sym, (shares, cb)) in &holdings {
            let ticker = Ticker::try_new(sym).map_err(|e| bad_request(&e.to_string()))?;
            if *shares <= Decimal::ZERO {
                return Err(bad_request("resulting shares must be strictly positive"));
            }
            uploaded.push(UploadedPosition {
                ticker,
                shares: *shares,
                cost_basis: cb.map(Money::from_decimal),
            });
        }
        state
            .position_source
            .upsert_account(
                user.id(),
                &clean_label,
                acct_ty,
                &uploaded,
                chrono::Utc::now(),
            )
            .await
            .map_err(|e| internal_error(e.to_string()))?;
    }

    let mut cash_updated = false;
    if let Some(raw_cash) = proposed_cash_balance
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let cash_money =
            Money::try_parse("cash_balance", raw_cash).map_err(|e| bad_request(&e.to_string()))?;
        let reserved = all_balances
            .iter()
            .find(|b| b.account_label == clean_label)
            .is_some_and(|b| b.reserved);
        let cb = CashBalance {
            account_label: clean_label.clone(),
            balance: cash_money,
            reserved,
        };
        state
            .balance_source
            .upsert(user.id(), &cb)
            .await
            .map_err(|e| internal_error(e.to_string()))?;
        cash_updated = true;
    }

    let pos_count = u32::try_from(holdings.len()).unwrap_or(u32::MAX);
    Ok(ApplyTradeResultDto {
        message: format!(
            "Applied {} action(s) to {} ({} holding(s){}).",
            actions.len(),
            clean_label,
            pos_count,
            if cash_updated {
                ", cash balance updated"
            } else {
                ""
            }
        ),
        positions_count: pos_count,
        cash_updated,
    })
}

#[cfg(feature = "server")]
fn bad_request(msg: &str) -> ServerFnError {
    ServerFnError::ServerError {
        message: msg.to_owned(),
        code: 400,
        details: None,
    }
}

#[cfg(feature = "server")]
fn internal_error(msg: String) -> ServerFnError {
    ServerFnError::ServerError {
        message: msg,
        code: 500,
        details: None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn baseline_diff_classifies_added_updated_unchanged_removed_and_preserves_drip() {
        let existing = vec![
            ("VTI".to_owned(), Decimal::from_str("100").unwrap(), true),
            ("SCHD".to_owned(), Decimal::from_str("50").unwrap(), true),
            ("OLD".to_owned(), Decimal::from_str("10").unwrap(), false),
        ];
        let incoming = vec![
            UploadedPositionDto {
                ticker: "VTI".to_owned(),
                shares: "125.5".to_owned(),
                cost_basis: Some("30100".to_owned()),
                unit_price: None,
            },
            UploadedPositionDto {
                ticker: "SCHD".to_owned(),
                shares: "50".to_owned(),
                cost_basis: None,
                unit_price: None,
            },
            UploadedPositionDto {
                ticker: "VXUS".to_owned(),
                shares: "40".to_owned(),
                cost_basis: Some("2400".to_owned()),
                unit_price: None,
            },
        ];

        let diff = compute_baseline_diff(&existing, &incoming);
        assert_eq!(diff.len(), 4);

        let vti = diff.iter().find(|r| r.ticker == "VTI").unwrap();
        assert_eq!(vti.status, "updated");
        assert!(vti.drip_preserved);

        let schd = diff.iter().find(|r| r.ticker == "SCHD").unwrap();
        assert_eq!(schd.status, "unchanged");
        assert!(schd.drip_preserved);

        let vxus = diff.iter().find(|r| r.ticker == "VXUS").unwrap();
        assert_eq!(vxus.status, "added");
        assert!(!vxus.drip_preserved);

        let old = diff.iter().find(|r| r.ticker == "OLD").unwrap();
        assert_eq!(old.status, "removed");
        assert_eq!(old.old_shares.as_deref(), Some("10"));
    }
}
