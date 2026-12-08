//! Read-only Key Vault / Secret-Store Plaid sync (`BUDGET-PLAID-TOKEN-VAULT-1`,
//! `BUDGET-MONEY-1`, `BUDGET-PLAID-SIGN-1`, `BUDGET-AUTH-GATE-1`).
//!
//! ## Zero-Item-Burn Security Architecture
//! - This module **never** calls `/link/token/create` or `/item/public_token/exchange`.
//!   New Plaid Items are created strictly outside the app following
//!   `docs/PLAID_TOKEN_RUNBOOK.md`.
//! - Pre-existing `access_token`s are read on demand from [`SecretVault`]
//!   (**Azure Key Vault** via `KEY_VAULT_URL` in production or local `az login`;
//!   `EnvSecretVault` fallback allowed **only** when `PLAID_ENV=sandbox`) and
//!   dropped immediately after the Plaid HTTPS call.
//! - Raw tokens are NEVER logged, NEVER stored in PostgreSQL, and NEVER sent to
//!   the browser.
//! - When Plaid returns `ITEM_LOGIN_REQUIRED`, the institution is recorded in
//!   `external_sync_connections` (`status = 'login_required'`) so the UI alerts
//!   the user to run Link **Update Mode** (`0` extra Trial Items).

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// Non-secret status of the read-only Plaid Key Vault sync configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaidVaultStatusDto {
    /// `true` when `PLAID_CLIENT_ID`, `PLAID_SECRET`, and `PLAID_TOKEN_REFS`
    /// are configured.
    pub configured: bool,
    /// `"sandbox"` or `"production"`.
    pub environment: String,
    /// `true` when reading tokens from Azure Key Vault (`KEY_VAULT_URL` set).
    pub vault_backed: bool,
    /// Number of configured secret references in `PLAID_TOKEN_REFS`.
    pub item_count: usize,
}

/// Summary returned by [`sync_plaid_vault_accounts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaidVaultSyncResultDto {
    /// Number of configured Plaid Items processed.
    pub items_processed: usize,
    /// Number of new bank/card transactions imported into `/pending`.
    pub transactions_imported: usize,
    /// Number of duplicate transactions skipped.
    pub transactions_skipped_dup: usize,
    /// Number of transactions skipped before `tracking_start_date`.
    pub transactions_skipped_cutover: usize,
    /// Number of checking/savings/brokerage cash balances updated.
    pub cash_balances_updated: usize,
    /// Number of brokerage accounts whose holdings were synced via API.
    pub investment_accounts_synced: usize,
    /// Total investment positions upserted across synced brokerage accounts.
    pub positions_upserted: usize,
    /// Institutions that returned `ITEM_LOGIN_REQUIRED` (run Update Mode!).
    pub login_required_institutions: Vec<String>,
    /// Non-fatal per-item error messages (never containing secret material).
    pub warnings: Vec<String>,
}

/// Which Plaid product family a configured token reference targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaidTokenProduct {
    /// Banking / credit cards (`/accounts/balance/get` + `/transactions/sync`).
    Transactions,
    /// Brokerages (`/investments/holdings/get`).
    Investments,
}

/// One parsed entry from `PLAID_TOKEN_REFS` (`<slug>:<product>:<secret_name>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaidTokenRef {
    /// Institution slug (e.g. `"morgan-stanley"`, `"bofa"`, `"synchrony"`).
    pub institution_slug: String,
    /// Target product family.
    pub product: PlaidTokenProduct,
    /// Secret name in Azure Key Vault (or env var name in Sandbox).
    pub secret_name: String,
}

/// Parse `PLAID_TOKEN_REFS` entries of the form
/// `slug:transactions|investments:secret_name` (comma-separated).
#[must_use]
pub fn parse_plaid_token_refs(raw: &str) -> Vec<PlaidTokenRef> {
    let mut out = Vec::new();
    for entry in raw.split(',') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(3, ':');
        let (Some(slug), Some(prod_raw), Some(secret)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let slug = slug.trim();
        let secret = secret.trim();
        if slug.is_empty() || secret.is_empty() {
            continue;
        }
        let product = match prod_raw.trim().to_ascii_lowercase().as_str() {
            "transactions" | "banking" | "bank" => PlaidTokenProduct::Transactions,
            "investments" | "holdings" | "brokerage" => PlaidTokenProduct::Investments,
            _ => continue,
        };
        out.push(PlaidTokenRef {
            institution_slug: slug.to_owned(),
            product,
            secret_name: secret.to_owned(),
        });
    }
    out
}

/// Map a short institution slug to a human display name matching existing
/// account labels in `budget-tracker`.
#[must_use]
pub fn display_institution_name(slug: &str) -> String {
    match slug.trim().to_ascii_lowercase().as_str() {
        "bofa" | "bank-of-america" | "bankofamerica" => "Bank of America".to_owned(),
        "synchrony" => "Synchrony".to_owned(),
        "morgan-stanley" | "morganstanley" | "ms" => "Morgan Stanley".to_owned(),
        "schwab" | "charles-schwab" => "Charles Schwab".to_owned(),
        "fidelity" => "Fidelity".to_owned(),
        "chase" => "Chase".to_owned(),
        "vanguard" => "Vanguard".to_owned(),
        "sandbox-bank" => "Plaid Sandbox Bank".to_owned(),
        "sandbox-brokerage" => "Plaid Sandbox Brokerage".to_owned(),
        other => other
            .split(['-', '_'])
            .filter(|w| !w.is_empty())
            .map(|w| {
                let mut chars = w.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Format a normalized account label (`"Bank of America ••••9428"`) matching
/// existing CSV/cash account labels so API sync updates rows in place.
#[must_use]
pub fn format_plaid_account_label(
    institution: &str,
    account_name: &str,
    mask: Option<&str>,
) -> String {
    let clean_mask = mask.map(str::trim).filter(|m| !m.is_empty());
    match clean_mask {
        Some(m) => format!("{institution} ••••{m}"),
        None => {
            let trimmed_name = account_name.trim();
            if trimmed_name.is_empty() {
                institution.to_owned()
            } else {
                format!("{institution} — {trimmed_name}")
            }
        }
    }
}

/// Determine whether a Plaid investment holding represents true brokerage sweep
/// cash (routed to `cash_balances`) rather than an equity/ETF/crypto position.
///
/// Plaid marks some cryptocurrencies (e.g. `BTC`) with `is_cash_equivalent: true`,
/// so we explicitly exclude `cryptocurrency` from cash balances.
#[must_use]
pub fn is_plaid_cash_holding(
    security_type: Option<&str>,
    ticker: Option<&str>,
    is_cash_equiv: Option<bool>,
) -> bool {
    let sec_type = security_type
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if sec_type == "cryptocurrency" || sec_type == "crypto" {
        return false;
    }
    if sec_type == "cash" {
        return true;
    }
    if let Some(t) = ticker
        && t.trim().eq_ignore_ascii_case("CUR:USD")
    {
        return true;
    }
    is_cash_equiv.unwrap_or(false) && sec_type.is_empty()
}

/// Derive a valid domain [`budget_domain::portfolio::Ticker`] for a Plaid
/// investment holding, falling back to a deterministic uppercase slug when a
/// workplace 401(k) CIT fund has `ticker_symbol: None`.
///
/// Returns `(ticker, is_synthetic)` so callers know whether to seed
/// `manual_unit_price` + `benchmark_base_price` (`SPY`) for S&P 500 proxy pricing.
#[must_use]
pub fn derive_plaid_ticker(
    ticker_symbol: Option<&str>,
    security_name: Option<&str>,
    security_id: &str,
) -> Option<(budget_domain::portfolio::Ticker, bool)> {
    use budget_domain::portfolio::Ticker;

    if let Some(raw) = ticker_symbol.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(t) = Ticker::try_new(raw)
    {
        return Some((t, false));
    }

    // Build a deterministic 2..=10-char uppercase alphanumeric slug from
    // `security_name` (or `security_id` suffix) so unpriced 401(k) CITs still
    // upsert cleanly into `positions` and receive S&P 500 proxy valuation.
    let source = security_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(security_id);
    let mut slug: String = source
        .chars()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase())
        .take(10)
        .collect();
    if slug.len() < 2 {
        slug = security_id
            .chars()
            .filter(char::is_ascii_alphabetic)
            .map(|c| c.to_ascii_uppercase())
            .take(10)
            .collect();
    }
    if slug.is_empty() {
        slug = "FUND".to_owned();
    }
    Ticker::try_new(&slug).ok().map(|t| (t, true))
}

/// Check whether the read-only Plaid Key Vault sync is configured
/// (`BUDGET-AUTH-GATE-1`). Returns only non-secret status metadata.
///
/// # Errors
/// Returns `ServerFnError` (401) if unauthenticated.
#[allow(clippy::unused_async)]
#[server]
pub async fn plaid_vault_sync_status() -> Result<PlaidVaultStatusDto, ServerFnError> {
    use crate::services::gate::require_authed_user;

    let _user = require_authed_user().await?;
    let has_creds = std::env::var("PLAID_CLIENT_ID")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
        && std::env::var("PLAID_SECRET")
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
    let refs = std::env::var("PLAID_TOKEN_REFS")
        .ok()
        .map(|raw| parse_plaid_token_refs(&raw))
        .unwrap_or_default();
    let environment = if std::env::var("PLAID_ENV").ok().as_deref() == Some("production") {
        "production".to_owned()
    } else {
        "sandbox".to_owned()
    };
    let vault_backed = std::env::var("KEY_VAULT_URL")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());

    Ok(PlaidVaultStatusDto {
        configured: has_creds && !refs.is_empty() && (vault_backed || environment == "sandbox"),
        environment,
        vault_backed,
        item_count: refs.len(),
    })
}

/// Run a read-only sync across all Plaid access tokens referenced in
/// `PLAID_TOKEN_REFS` (`BUDGET-AUTH-GATE-1`, `BUDGET-PLAID-TOKEN-VAULT-1`).
///
/// - Reads tokens from Azure Key Vault (`KEY_VAULT_URL`) in production (or
///   `EnvSecretVault` in `PLAID_ENV=sandbox` when `KEY_VAULT_URL` is unset).
/// - Never creates Plaid Items and never writes raw tokens to Postgres.
/// - Syncs banking/card balances + transactions (`transactions` items) and
///   brokerage holdings + sweep cash (`investments` items).
///
/// # Errors
/// Returns `ServerFnError` (401) if unauthenticated, `503` if not configured,
/// or `500` on unexpected internal failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn sync_plaid_vault_accounts() -> Result<PlaidVaultSyncResultDto, ServerFnError> {
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::Arc;

    use budget_domain::auth::SecretVault;
    use budget_domain::enums::{AccountType, TransactionSource, TransactionStatus};
    use budget_domain::ids::{MonthId, TransactionId};
    use budget_domain::money::Money;
    use budget_domain::plaid_api::PlaidApi;
    use budget_domain::portfolio::{CashBalance, Ticker, UploadedPosition};
    use budget_domain::transaction::Transaction;
    use budget_infrastructure::auth::{AzureKeyVault, EnvSecretVault};
    use budget_infrastructure::plaid::{HttpPlaidApi, PlaidCredentials, PlaidEnvironment};
    use chrono::{Datelike, Utc};
    use dioxus::fullstack::FullstackContext;
    use dioxus::fullstack::axum::Extension;
    use rust_decimal::Decimal;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    use crate::server_state::{AppState, MonthViewState, PortfolioState, TriageState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let client_id = std::env::var("PLAID_CLIENT_ID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| ServerFnError::ServerError {
            message: "PLAID_CLIENT_ID is not set in .env".to_owned(),
            code: 503,
            details: None,
        })?;
    let secret = std::env::var("PLAID_SECRET")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| ServerFnError::ServerError {
            message: "PLAID_SECRET is not set in .env".to_owned(),
            code: 503,
            details: None,
        })?;
    let refs_raw = std::env::var("PLAID_TOKEN_REFS")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| ServerFnError::ServerError {
            message: "PLAID_TOKEN_REFS is not set. Add entries like bofa:transactions:plaid-access-bofa (see docs/PLAID_TOKEN_RUNBOOK.md).".to_owned(),
            code: 503,
            details: None,
        })?;
    let token_refs = parse_plaid_token_refs(&refs_raw);
    if token_refs.is_empty() {
        return Err(ServerFnError::ServerError {
            message: "PLAID_TOKEN_REFS contained no valid slug:product:secret_name entries."
                .to_owned(),
            code: 400,
            details: None,
        });
    }

    let is_prod = std::env::var("PLAID_ENV").ok().as_deref() == Some("production");
    let environment = if is_prod {
        PlaidEnvironment::Production
    } else {
        PlaidEnvironment::Sandbox
    };

    let vault: Arc<dyn SecretVault> = match std::env::var("KEY_VAULT_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        Some(url) => {
            Arc::new(
                AzureKeyVault::new(&url).map_err(|e| ServerFnError::ServerError {
                    message: format!("Key Vault init failed: {e}"),
                    code: 500,
                    details: None,
                })?,
            )
        }
        None if !is_prod => Arc::new(EnvSecretVault::from_env()),
        None => {
            return Err(ServerFnError::ServerError {
                message: "KEY_VAULT_URL is required when PLAID_ENV=production (BUDGET-PLAID-TOKEN-VAULT-1).".to_owned(),
                code: 503,
                details: None,
            });
        }
    };

    let api =
        HttpPlaidApi::with_default_client(PlaidCredentials { client_id, secret }, environment);
    let Extension(app) = FullstackContext::extract::<Extension<AppState>, _>()
        .await
        .map_err(|_| ServerFnError::ServerError {
            message: "app state unavailable".to_owned(),
            code: 500,
            details: None,
        })?;
    let month_view = MonthViewState::extract().await?;
    let portfolio = PortfolioState::extract().await?;
    let triage = TriageState::extract().await.ok();

    let tracking_start = app
        .users
        .find_by_id(user.id())
        .await
        .ok()
        .flatten()
        .map(|u| u.tracking_start_date);

    let existing_balances: HashMap<String, bool> = portfolio
        .balance_source
        .balances_for_user(user.id())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|b| (b.account_label, b.reserved))
        .collect();

    let mut result = PlaidVaultSyncResultDto {
        items_processed: 0,
        transactions_imported: 0,
        transactions_skipped_dup: 0,
        transactions_skipped_cutover: 0,
        cash_balances_updated: 0,
        investment_accounts_synced: 0,
        positions_upserted: 0,
        login_required_institutions: Vec::new(),
        warnings: Vec::new(),
    };

    let now = Utc::now();

    for tref in &token_refs {
        let inst_name = display_institution_name(&tref.institution_slug);
        let access_token = match vault.get_secret(&tref.secret_name).await {
            Ok(tok) if !tok.trim().is_empty() => tok,
            Ok(_) => {
                result.warnings.push(format!(
                    "{inst_name}: secret '{}' was empty",
                    tref.secret_name
                ));
                continue;
            }
            Err(e) => {
                result.warnings.push(format!(
                    "{inst_name}: could not read secret '{}' from vault ({e})",
                    tref.secret_name
                ));
                continue;
            }
        };

        result.items_processed += 1;

        match tref.product {
            PlaidTokenProduct::Transactions => {
                let mut plaid_acct_to_domain_id: HashMap<String, budget_domain::ids::AccountId> =
                    HashMap::new();

                // 1) Depository cash balances -> cash_balances (Personal Cash)
                //    + resolve/create Account rows so `/pending` shows bank/card labels.
                match api.get_accounts_balance(&access_token).await {
                    Ok(bal_resp) => {
                        for acct in &bal_resp.accounts {
                            if let Some(acct_repo) =
                                triage.as_ref().and_then(|t| t.accounts.as_deref())
                                && let Some(domain_aid) = resolve_or_create_plaid_account(
                                    acct_repo,
                                    user.id(),
                                    &inst_name,
                                    acct.mask.as_deref(),
                                    map_plaid_account_type(
                                        &acct.account_type,
                                        acct.subtype.as_deref(),
                                    ),
                                )
                                .await
                            {
                                plaid_acct_to_domain_id.insert(acct.account_id.clone(), domain_aid);
                            }

                            let ty = acct.account_type.to_ascii_lowercase();
                            if ty == "depository"
                                && let Some(curr) = acct.balances.current
                                && curr >= Decimal::ZERO
                            {
                                let label = format_plaid_account_label(
                                    &inst_name,
                                    &acct.name,
                                    acct.mask.as_deref(),
                                );
                                let reserved =
                                    existing_balances.get(&label).copied().unwrap_or(false);
                                let cb = CashBalance {
                                    account_label: label,
                                    balance: Money::from_decimal(curr).round_to_cents(),
                                    reserved,
                                };
                                if portfolio
                                    .balance_source
                                    .upsert(user.id(), &cb)
                                    .await
                                    .is_ok()
                                {
                                    result.cash_balances_updated += 1;
                                }
                            }
                        }
                    }
                    Err(e) if HttpPlaidApi::is_item_login_required(&e) => {
                        record_plaid_connection_status(
                            portfolio.settings_db.as_deref(),
                            user.id(),
                            &inst_name,
                            "login_required",
                            Some("ITEM_LOGIN_REQUIRED — run Update Mode per docs/PLAID_TOKEN_RUNBOOK.md"),
                        )
                        .await;
                        result.login_required_institutions.push(inst_name.clone());
                        continue;
                    }
                    Err(e) => {
                        result
                            .warnings
                            .push(format!("{inst_name}: balance fetch failed ({e})"));
                    }
                }

                // 2) Transactions sync -> /pending (idempotent dedup)
                let mut cursor: Option<String> = None;
                let mut month_cache: HashMap<(i32, i32), MonthId> = HashMap::new();
                let mut existing_plaid_ids: HashSet<String> = HashSet::new();
                let mut existing_sigs: HashSet<(chrono::NaiveDate, Money, String)> = HashSet::new();
                let mut loaded_months: HashSet<MonthId> = HashSet::new();

                for _ in 0..20 {
                    match api
                        .transactions_sync(&access_token, cursor.as_deref())
                        .await
                    {
                        Ok(page) => {
                            for ptxn in &page.added {
                                if let Some(cutover) = tracking_start
                                    && ptxn.date < cutover
                                {
                                    result.transactions_skipped_cutover += 1;
                                    continue;
                                }
                                // Single sign-flip boundary (`BUDGET-PLAID-SIGN-1`).
                                let signed_amount =
                                    Money::from_decimal(-ptxn.amount).round_to_cents();
                                if signed_amount.is_zero() {
                                    continue;
                                }
                                let desc = ptxn.name.trim().to_owned();
                                if desc.is_empty() {
                                    continue;
                                }

                                let ym = (
                                    ptxn.date.year(),
                                    i32::try_from(ptxn.date.month()).unwrap_or(1),
                                );
                                let month_id = if let Some(mid) = month_cache.get(&ym) {
                                    *mid
                                } else if let Ok(Some(existing_m)) = month_view
                                    .months
                                    .find_by_year_month(user.id(), ym.0, ym.1)
                                    .await
                                {
                                    month_cache.insert(ym, existing_m.id);
                                    existing_m.id
                                } else {
                                    let Ok(curr) = month_view
                                        .lifecycle
                                        .ensure_current_month(user.id(), now)
                                        .await
                                    else {
                                        continue;
                                    };
                                    month_cache.insert(ym, curr.id);
                                    curr.id
                                };

                                if loaded_months.insert(month_id)
                                    && let Ok(existing) =
                                        month_view.transactions.list_for_month(month_id).await
                                {
                                    for ex in existing {
                                        if let Some(pid) = ex.plaid_transaction_id {
                                            existing_plaid_ids.insert(pid);
                                        }
                                        existing_sigs.insert((
                                            ex.date,
                                            ex.amount,
                                            ex.description.trim().to_ascii_lowercase(),
                                        ));
                                    }
                                }

                                let sig = (ptxn.date, signed_amount, desc.to_ascii_lowercase());
                                if existing_plaid_ids.contains(&ptxn.transaction_id)
                                    || existing_sigs.contains(&sig)
                                {
                                    result.transactions_skipped_dup += 1;
                                    continue;
                                }

                                let status = if ptxn.pending {
                                    TransactionStatus::Pending
                                } else {
                                    TransactionStatus::Settled
                                };
                                let domain_txn = Transaction {
                                    id: TransactionId::generate(),
                                    user_id: user.id(),
                                    month_id,
                                    category_id: None,
                                    account_id: plaid_acct_to_domain_id
                                        .get(&ptxn.account_id)
                                        .copied(),
                                    date: ptxn.date,
                                    amount: signed_amount,
                                    description: desc,
                                    source: TransactionSource::Plaid,
                                    plaid_transaction_id: Some(ptxn.transaction_id.clone()),
                                    status,
                                    income_kind: None,
                                    is_rollover: false,
                                    is_fund_draw: false,
                                    matched_transaction_id: None,
                                    comment: None,
                                    is_transfer: false,
                                    plaid_category: ptxn.plaid_category.clone(),
                                    created_at: now,
                                    updated_at: now,
                                };
                                if month_view
                                    .transactions
                                    .save(&domain_txn, None)
                                    .await
                                    .is_ok()
                                {
                                    existing_plaid_ids.insert(ptxn.transaction_id.clone());
                                    existing_sigs.insert(sig);
                                    result.transactions_imported += 1;
                                }
                            }
                            cursor = Some(page.next_cursor);
                            if !page.has_more {
                                break;
                            }
                        }
                        Err(e) if HttpPlaidApi::is_item_login_required(&e) => {
                            record_plaid_connection_status(
                                portfolio.settings_db.as_deref(),
                                user.id(),
                                &inst_name,
                                "login_required",
                                Some("ITEM_LOGIN_REQUIRED — run Update Mode per docs/PLAID_TOKEN_RUNBOOK.md"),
                            )
                            .await;
                            result.login_required_institutions.push(inst_name.clone());
                            break;
                        }
                        Err(e) => {
                            result
                                .warnings
                                .push(format!("{inst_name}: transactions sync failed ({e})"));
                            break;
                        }
                    }
                }
                if !result.login_required_institutions.contains(&inst_name) {
                    record_plaid_connection_status(
                        portfolio.settings_db.as_deref(),
                        user.id(),
                        &inst_name,
                        "connected",
                        None,
                    )
                    .await;
                }
            }
            PlaidTokenProduct::Investments => {
                match api.get_investments_holdings(&access_token).await {
                    Ok(resp) => {
                        let acct_map: HashMap<&str, _> = resp
                            .accounts
                            .iter()
                            .map(|a| (a.account_id.as_str(), a))
                            .collect();
                        let sec_map: HashMap<&str, _> = resp
                            .securities
                            .iter()
                            .map(|s| (s.security_id.as_str(), s))
                            .collect();

                        // Group holdings & cash equivalents by normalized account label.
                        let mut positions_by_acct: BTreeMap<
                            String,
                            (AccountType, Vec<UploadedPosition>),
                        > = BTreeMap::new();
                        // Fallback institution_price for holdings without a standard ticker
                        // (e.g. workplace 401(k) CIT funds) so SPY proxy valuation works.
                        let mut fallback_unit_prices: Vec<(String, String, Decimal)> = Vec::new();
                        let mut cash_by_acct: BTreeMap<String, Decimal> = BTreeMap::new();

                        for h in &resp.holdings {
                            let Some(acct) = acct_map.get(h.account_id.as_str()) else {
                                continue;
                            };
                            let label = format_plaid_account_label(
                                &inst_name,
                                &acct.name,
                                acct.mask.as_deref(),
                            );
                            let sec = sec_map.get(h.security_id.as_str());
                            let ticker_opt = sec.and_then(|s| s.ticker_symbol.as_deref());
                            let sec_name = sec.and_then(|s| s.name.as_deref());
                            let sec_type = sec.and_then(|s| s.security_type.as_deref());
                            let is_cash_equiv = sec.and_then(|s| s.is_cash_equivalent);

                            if is_plaid_cash_holding(sec_type, ticker_opt, is_cash_equiv) {
                                if h.institution_value >= Decimal::ZERO {
                                    *cash_by_acct.entry(label).or_insert(Decimal::ZERO) +=
                                        h.institution_value;
                                }
                                continue;
                            }

                            if h.quantity <= Decimal::ZERO {
                                continue;
                            }
                            let Some((ticker, is_synthetic)) =
                                derive_plaid_ticker(ticker_opt, sec_name, &h.security_id)
                            else {
                                continue;
                            };
                            if is_synthetic && h.institution_price > Decimal::ZERO {
                                fallback_unit_prices.push((
                                    label.clone(),
                                    ticker.as_str().to_owned(),
                                    h.institution_price,
                                ));
                            }
                            let cost_basis = h
                                .cost_basis
                                .filter(|cb| *cb >= Decimal::ZERO)
                                .map(|cb| Money::from_decimal(cb).round_to_cents());
                            let acct_type =
                                map_plaid_account_type(&acct.account_type, acct.subtype.as_deref());
                            positions_by_acct
                                .entry(label)
                                .or_insert_with(|| (acct_type, Vec::new()))
                                .1
                                .push(UploadedPosition {
                                    ticker,
                                    shares: h.quantity,
                                    cost_basis,
                                });
                        }

                        for (label, (acct_type, uploaded)) in positions_by_acct {
                            let count = uploaded.len();
                            if portfolio
                                .position_source
                                .upsert_account(user.id(), &label, acct_type, &uploaded, now)
                                .await
                                .is_ok()
                            {
                                result.investment_accounts_synced += 1;
                                result.positions_upserted += count;

                                // Mark account api_managed = true so CSV/DRIP never overwrite API holdings.
                                if let Some(db) = portfolio.settings_db.as_deref() {
                                    let stmt = Statement::from_sql_and_values(
                                        DbBackend::Postgres,
                                        r"
                                        INSERT INTO portfolio_account_settings
                                            (user_id, account_label, api_managed, updated_at)
                                        VALUES ($1, $2, TRUE, NOW())
                                        ON CONFLICT (user_id, account_label)
                                        DO UPDATE SET api_managed = TRUE, updated_at = NOW()
                                        ",
                                        vec![user.id().value().into(), label.clone().into()],
                                    );
                                    let _ = db.execute(stmt).await;
                                }
                            }
                        }

                        // Persist institution_price + current SPY benchmark for any
                        // no-ticker 401(k) CIT funds so live S&P 500 proxy estimation works.
                        if !fallback_unit_prices.is_empty()
                            && let Some(db) = portfolio.settings_db.as_deref()
                        {
                            let spy_price = if let Ok(spy) = Ticker::try_new("SPY") {
                                portfolio
                                    .market
                                    .quote(&spy)
                                    .await
                                    .ok()
                                    .flatten()
                                    .map(|q| q.price.as_decimal())
                            } else {
                                None
                            };
                            for (label, ticker_str, unit_price) in fallback_unit_prices {
                                let stmt = Statement::from_sql_and_values(
                                    DbBackend::Postgres,
                                    r"
                                    UPDATE positions
                                    SET manual_unit_price = $1,
                                        benchmark_base_price = COALESCE($2, benchmark_base_price)
                                    WHERE user_id = $3
                                      AND account_label = $4
                                      AND ticker = $5
                                    ",
                                    vec![
                                        unit_price.into(),
                                        spy_price.into(),
                                        user.id().value().into(),
                                        label.into(),
                                        ticker_str.into(),
                                    ],
                                );
                                let _ = db.execute(stmt).await;
                            }
                        }

                        for (label, cash_total) in cash_by_acct {
                            let reserved = existing_balances.get(&label).copied().unwrap_or(false);
                            let cb = CashBalance {
                                account_label: label,
                                balance: Money::from_decimal(cash_total).round_to_cents(),
                                reserved,
                            };
                            if portfolio
                                .balance_source
                                .upsert(user.id(), &cb)
                                .await
                                .is_ok()
                            {
                                result.cash_balances_updated += 1;
                            }
                        }

                        record_plaid_connection_status(
                            portfolio.settings_db.as_deref(),
                            user.id(),
                            &inst_name,
                            "connected",
                            None,
                        )
                        .await;
                    }
                    Err(e) if HttpPlaidApi::is_item_login_required(&e) => {
                        record_plaid_connection_status(
                            portfolio.settings_db.as_deref(),
                            user.id(),
                            &inst_name,
                            "login_required",
                            Some("ITEM_LOGIN_REQUIRED — run Update Mode per docs/PLAID_TOKEN_RUNBOOK.md"),
                        )
                        .await;
                        result.login_required_institutions.push(inst_name.clone());
                    }
                    Err(e) => {
                        result
                            .warnings
                            .push(format!("{inst_name}: holdings fetch failed ({e})"));
                    }
                }
            }
        }
    }

    Ok(result)
}

#[cfg(feature = "server")]
fn map_plaid_account_type(
    account_type: &str,
    subtype: Option<&str>,
) -> budget_domain::enums::AccountType {
    use budget_domain::enums::AccountType;
    let sub = subtype.unwrap_or_default().to_ascii_lowercase();
    if sub.contains("savings") || sub.contains("money market") {
        return AccountType::Savings;
    }
    match account_type.to_ascii_lowercase().as_str() {
        "depository" => AccountType::Checking,
        "credit" => AccountType::Credit,
        _ => AccountType::Investment,
    }
}

#[cfg(feature = "server")]
async fn resolve_or_create_plaid_account(
    accounts: &dyn budget_domain::repositories::PlaidItemRepository,
    user_id: budget_domain::ids::UserId,
    institution: &str,
    mask: Option<&str>,
    account_type: budget_domain::enums::AccountType,
) -> Option<budget_domain::ids::AccountId> {
    use budget_domain::account::Account;
    use budget_domain::ids::AccountId;

    let clean_mask = mask.map(str::trim).filter(|m| !m.is_empty());
    let existing = accounts.list_accounts(user_id).await.ok()?;
    if let Some(found) = existing.iter().find(|a| {
        let inst_match = a
            .institution_name
            .as_deref()
            .is_some_and(|x| x.eq_ignore_ascii_case(institution));
        let mask_match = match (a.account_mask.as_deref(), clean_mask) {
            (Some(x), Some(y)) => x == y,
            (None, None) => true,
            _ => false,
        };
        inst_match && mask_match
    }) {
        return Some(found.id);
    }

    let name = format_plaid_account_label(institution, "", clean_mask);
    let created = Account {
        id: AccountId::generate(),
        user_id,
        name,
        account_type,
        plaid_account_id: None,
        plaid_item_id: None,
        institution_name: Some(institution.to_owned()),
        account_mask: clean_mask.map(str::to_owned),
    };
    accounts.save_account(&created, None).await.ok()?;
    Some(created.id)
}

#[cfg(feature = "server")]
async fn record_plaid_connection_status(
    db: Option<&sea_orm::DatabaseConnection>,
    user_id: budget_domain::ids::UserId,
    institution_name: &str,
    status: &str,
    last_error: Option<&str>,
) {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    let Some(db) = db else {
        return;
    };
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        INSERT INTO external_sync_connections
            (user_id, provider, institution_name, status, last_error, last_synced_at, updated_at)
        VALUES ($1, 'plaid', $2, $3, $4, NOW(), NOW())
        ON CONFLICT (user_id, provider, institution_name)
        DO UPDATE SET status = EXCLUDED.status,
                      last_error = EXCLUDED.last_error,
                      last_synced_at = NOW(),
                      updated_at = NOW()
        ",
        vec![
            user_id.value().into(),
            institution_name.into(),
            status.into(),
            last_error.map(str::to_owned).into(),
        ],
    );
    let _ = db.execute(stmt).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plaid_token_refs_handles_mixed_valid_and_invalid_entries() {
        let parsed = parse_plaid_token_refs(
            "morgan-stanley:investments:plaid-access-morgan-stanley, bofa:transactions:plaid-access-bofa, bad_entry, schwab:unknown:secret",
        );
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].institution_slug, "morgan-stanley");
        assert_eq!(parsed[0].product, PlaidTokenProduct::Investments);
        assert_eq!(parsed[0].secret_name, "plaid-access-morgan-stanley");
        assert_eq!(parsed[1].institution_slug, "bofa");
        assert_eq!(parsed[1].product, PlaidTokenProduct::Transactions);
        assert_eq!(parsed[1].secret_name, "plaid-access-bofa");
    }

    #[test]
    fn cash_holding_classifier_separates_usd_sweep_from_crypto() {
        // USD sweep cash -> true
        assert!(is_plaid_cash_holding(
            Some("cash"),
            Some("CUR:USD"),
            Some(true)
        ));
        assert!(is_plaid_cash_holding(None, Some("CUR:USD"), Some(true)));
        // Crypto flagged as is_cash_equivalent by Plaid Sandbox -> false!
        assert!(!is_plaid_cash_holding(
            Some("cryptocurrency"),
            Some("BTC"),
            Some(true)
        ));
        // Regular equity -> false
        assert!(!is_plaid_cash_holding(
            Some("equity"),
            Some("AAPL"),
            Some(false)
        ));
    }

    #[test]
    fn account_label_formatting_matches_existing_budget_tracker_labels() {
        assert_eq!(
            format_plaid_account_label(&display_institution_name("bofa"), "Adv Plus", Some("9428")),
            "Bank of America ••••9428"
        );
        assert_eq!(
            format_plaid_account_label(
                &display_institution_name("morgan-stanley"),
                "Brokerage",
                Some("3329")
            ),
            "Morgan Stanley ••••3329"
        );
    }

    #[test]
    fn derive_plaid_ticker_handles_standard_and_401k_cit_holdings() {
        let std = derive_plaid_ticker(Some("VOO"), Some("Vanguard S&P 500 ETF"), "sec_1");
        assert!(std.is_some());
        if let Some((t, synthetic)) = std {
            assert_eq!(t.as_str(), "VOO");
            assert!(!synthetic);
        }

        // Workplace 401(k) CIT with ticker_symbol: None
        let cit = derive_plaid_ticker(None, Some("S&P 500 Index Trust"), "sec_cit_99");
        assert!(cit.is_some());
        if let Some((t, synthetic)) = cit {
            assert_eq!(t.as_str(), "SPINDEXTRU");
            assert!(synthetic);
        }
    }
}
