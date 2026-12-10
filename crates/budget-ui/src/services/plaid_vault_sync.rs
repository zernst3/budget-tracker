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
//! - Raw tokens are NEVER logged, NEVER stored in `PostgreSQL`, and NEVER sent to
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
    /// Number of existing transactions Plaid updated in place (amount or date
    /// corrections, and pending charges taken over by their settled charge).
    pub transactions_updated: usize,
    /// Number of transactions Plaid removed (e.g. cancelled pending charges).
    pub transactions_removed: usize,
    /// Number of charges entered before the switch to Plaid (Paste Pending, a
    /// cutover-day CSV) that a Plaid transaction took over in place.
    pub transactions_matched_pre_plaid: usize,
    /// Number of transactions skipped as dated before the cutover
    /// (`tracking_start_date`, or the day the Ledger switched to Plaid).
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
    /// One note per connection: whether Plaid checked with the institution
    /// just now (the pre-sync refresh), and if not, how old the data is.
    pub freshness: Vec<String>,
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

/// Split configured token refs into those whose surface is in Plaid mode (synced)
/// and those whose surface is in CSV mode (skipped, reported as a warning).
#[must_use]
pub fn partition_token_refs_by_modes(
    refs: Vec<PlaidTokenRef>,
    modes: budget_domain::DataSourceModes,
) -> (Vec<PlaidTokenRef>, Vec<PlaidTokenRef>) {
    refs.into_iter().partition(|r| match r.product {
        PlaidTokenProduct::Transactions => modes.ledger_plaid,
        PlaidTokenProduct::Investments => modes.portfolio_plaid,
    })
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
    if let Some(m) = clean_mask {
        format!("{institution} ••••{m}")
    } else {
        let trimmed_name = account_name.trim();
        if trimmed_name.is_empty() {
            institution.to_owned()
        } else {
            format!("{institution} — {trimmed_name}")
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
        "FUND".clone_into(&mut slug);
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
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn sync_plaid_vault_accounts() -> Result<PlaidVaultSyncResultDto, ServerFnError> {
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Arc;

    use budget_domain::auth::SecretVault;
    use budget_domain::enums::AccountType;
    use budget_domain::money::Money;
    use budget_domain::portfolio::{CashBalance, Ticker, UploadedPosition};
    use budget_infrastructure::auth::{AzureKeyVault, EnvSecretVault};
    use budget_infrastructure::plaid::{HttpPlaidApi, PlaidCredentials, PlaidEnvironment};
    use chrono::Utc;
    use dioxus::fullstack::FullstackContext;
    use dioxus::fullstack::axum::Extension;
    use rust_decimal::Decimal;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    use crate::server_state::{AppState, MonthViewState, PortfolioState, TriageState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    // Plaid writes only to the surfaces the user switched to Plaid mode (m0015).
    let modes = crate::services::data_source::load_modes(user.id()).await?;
    if !modes.ledger_plaid && !modes.portfolio_plaid {
        return Err(ServerFnError::ServerError {
            message: "Plaid mode is off for both the Ledger and the Portfolio. Switch a data \
                      source to Plaid (on /pending or /portfolio) before syncing."
                .to_owned(),
            code: 409,
            details: None,
        });
    }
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
    let (token_refs, skipped_refs) =
        partition_token_refs_by_modes(parse_plaid_token_refs(&refs_raw), modes);
    if token_refs.is_empty() && skipped_refs.is_empty() {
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

    // Every account label already in use (holdings + cash), so a Plaid account
    // updates its CSV-era account instead of duplicating it when the masks agree
    // (`match_existing_label`, e.g. "166" vs Plaid's "0166").
    let existing_position_labels: Vec<String> = portfolio
        .position_source
        .positions_for_user(user.id())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.account_label)
        .collect();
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
        transactions_updated: 0,
        transactions_removed: 0,
        transactions_matched_pre_plaid: 0,
        transactions_skipped_cutover: 0,
        cash_balances_updated: 0,
        investment_accounts_synced: 0,
        positions_upserted: 0,
        login_required_institutions: Vec::new(),
        warnings: Vec::new(),
        freshness: Vec::new(),
    };

    for skipped in &skipped_refs {
        result.warnings.push(format!(
            "{}: skipped ({} is in CSV mode)",
            display_institution_name(&skipped.institution_slug),
            match skipped.product {
                PlaidTokenProduct::Transactions => "Ledger",
                PlaidTokenProduct::Investments => "Portfolio",
            }
        ));
    }

    let now = Utc::now();
    // Today in the home timezone (D2): the reconcile window is a calendar date.
    let today = now
        .with_timezone(&chrono_tz::America::New_York)
        .date_naive();

    // Transactions are skipped before the later of day 1 (BUDGET-CUTOVER-1) and
    // the day the Ledger switched to Plaid, so CSV-imported rows are never
    // imported twice (docs/PLAID_SYNC_DESIGN.md §2.7).
    let transaction_cutover = tracking_start
        .into_iter()
        .chain(crate::services::data_source::load_ledger_plaid_since(user.id()).await?)
        .max()
        .unwrap_or(chrono::NaiveDate::MIN);
    // Ask Plaid to check with every institution now, all at once, before the
    // sync reads Plaid's data (`docs/PLAID_SYNC_DESIGN.md` §2.12): without it
    // the sync shows whatever Plaid fetched on its own schedule, hours ago.
    let tokens = futures::future::join_all(token_refs.iter().map(|r| {
        let vault = Arc::clone(&vault);
        async move { (r, vault.get_secret(&r.secret_name).await) }
    }))
    .await;
    let readable: Vec<(&PlaidTokenRef, String)> = tokens
        .into_iter()
        .filter_map(|(r, tok)| tok.ok().filter(|t| !t.trim().is_empty()).map(|t| (r, t)))
        .collect();
    let checks = crate::services::plaid_freshness::refresh_all(
        &api,
        &readable,
        budget_infrastructure::plaid::RefreshTiming::SYNC_BUTTON,
    )
    .await;
    drop(readable);
    result.freshness = checks
        .iter()
        .map(crate::services::plaid_freshness::freshness_note)
        .collect();

    // A carryover correction is posted in the current month, so open it first
    // (the same lazy init the Ledger runs).
    if modes.ledger_plaid {
        month_view
            .lifecycle
            .ensure_current_month(user.id(), now)
            .await
            .map_err(|e| ServerFnError::ServerError {
                message: format!("could not open the current month: {e}"),
                code: 500,
                details: None,
            })?;
    }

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
                // The local bookkeeping row for this token (its cursor's home;
                // nothing is created at Plaid, docs/PLAID_SYNC_DESIGN.md §2.2).
                let Some(plaid_service) = triage.as_ref().and_then(|t| t.plaid.clone()) else {
                    result.warnings.push(format!(
                        "{inst_name}: transaction sync is not wired on this server"
                    ));
                    continue;
                };
                let item = match plaid_service
                    .register_vault_token(user.id(), &inst_name, &tref.secret_name)
                    .await
                {
                    Ok(item) => item,
                    Err(e) => {
                        result
                            .warnings
                            .push(format!("{inst_name}: could not register the token ({e})"));
                        continue;
                    }
                };

                // 1) Depository cash balances -> cash_balances (Personal Cash)
                //    + resolve/create Account rows so `/pending` shows bank/card labels.
                match api.get_accounts_balance(&access_token).await {
                    Ok(bal_resp) => {
                        // Every mask at this login, so a short CSV mask ("000")
                        // is only reused when one Plaid account here can claim it.
                        let item_masks: Vec<&str> = bal_resp
                            .accounts
                            .iter()
                            .filter_map(|a| a.mask.as_deref())
                            .collect();
                        for acct in &bal_resp.accounts {
                            // Link the account row to Plaid's ids so the engine
                            // labels every synced transaction with its account.
                            if let Some(acct_repo) =
                                triage.as_ref().and_then(|t| t.accounts.as_deref())
                            {
                                let _ = resolve_or_create_plaid_account(
                                    acct_repo,
                                    user.id(),
                                    &inst_name,
                                    acct.mask.as_deref(),
                                    map_plaid_account_type(
                                        &acct.account_type,
                                        acct.subtype.as_deref(),
                                    ),
                                    PlaidAccountLink {
                                        plaid_account_id: &acct.account_id,
                                        plaid_item_id: Some(item.id),
                                        item_masks: &item_masks,
                                    },
                                )
                                .await;
                            }

                            let ty = acct.account_type.to_ascii_lowercase();
                            if ty == "depository"
                                && let Some(curr) = acct.balances.current
                                && curr >= Decimal::ZERO
                            {
                                // Reuse the CSV-era label when the masks agree
                                // ("••••166" vs Plaid's "0166") so the account is
                                // updated rather than duplicated.
                                let label = match_existing_label(
                                    existing_balances.keys().map(String::as_str),
                                    &inst_name,
                                    acct.mask.as_deref(),
                                    &item_masks,
                                )
                                .unwrap_or_else(|| {
                                    format_plaid_account_label(
                                        &inst_name,
                                        &acct.name,
                                        acct.mask.as_deref(),
                                    )
                                });
                                let reserved =
                                    existing_balances.get(&label).copied().unwrap_or(false);
                                let cb = CashBalance {
                                    account_label: label,
                                    balance: Money::from_decimal(curr).round_to_cents(),
                                    reserved,
                                };
                                // Keep the bank's own "available" figure from
                                // the same fetch (m0025, `/cash-flow`); `None`
                                // when Plaid did not report one.
                                let available = acct
                                    .balances
                                    .available
                                    .map(|a| Money::from_decimal(a).round_to_cents());
                                if portfolio
                                    .balance_source
                                    .upsert_with_available(user.id(), &cb, available)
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

                // 2) Transactions -> /pending through the cursor-sync engine
                //    (docs/PLAID_SYNC_DESIGN.md §2.3): added / modified / removed,
                //    pending charges taken over by their settled charge, carryover
                //    corrections for rolled months, one unit of work per page.
                match plaid_service
                    .sync_vault_item(&item, transaction_cutover, today)
                    .await
                {
                    Ok(summary) => {
                        result.transactions_imported += summary.added;
                        result.transactions_updated += summary.modified;
                        result.transactions_removed += summary.removed;
                        result.transactions_matched_pre_plaid += summary.adopted;
                        result.transactions_skipped_cutover += summary.skipped_pre_genesis;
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
                            .push(format!("{inst_name}: transactions sync failed ({e})"));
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
                        let item_masks: Vec<&str> = resp
                            .accounts
                            .iter()
                            .filter_map(|a| a.mask.as_deref())
                            .collect();
                        // Give every brokerage / 401(k) account a local account
                        // record, as the Transactions branch does for banks, so the
                        // goals review can attach an account profile to it (owner
                        // decision 2026-12-10, option (a)). The record is named like
                        // the holdings' label ("Fidelity ••••5207"), which is how
                        // `account_for_label` links positions and snapshots to it.
                        if let Some(acct_repo) = triage.as_ref().and_then(|t| t.accounts.as_deref())
                        {
                            for acct in &resp.accounts {
                                let _ = resolve_or_create_plaid_account(
                                    acct_repo,
                                    user.id(),
                                    &inst_name,
                                    acct.mask.as_deref(),
                                    map_plaid_account_type(
                                        &acct.account_type,
                                        acct.subtype.as_deref(),
                                    ),
                                    PlaidAccountLink {
                                        plaid_account_id: &acct.account_id,
                                        plaid_item_id: None,
                                        item_masks: &item_masks,
                                    },
                                )
                                .await;
                            }
                        }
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
                            let label = match_existing_label(
                                existing_position_labels
                                    .iter()
                                    .chain(existing_balances.keys())
                                    .map(String::as_str),
                                &inst_name,
                                acct.mask.as_deref(),
                                &item_masks,
                            )
                            .unwrap_or_else(|| {
                                format_plaid_account_label(
                                    &inst_name,
                                    &acct.name,
                                    acct.mask.as_deref(),
                                )
                            });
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
                            let Some((ticker, _synthetic)) =
                                derive_plaid_ticker(ticker_opt, sec_name, &h.security_id)
                            else {
                                continue;
                            };
                            // Store Plaid's daily price for EVERY holding, not only
                            // no-ticker CITs: a fund Plaid gives a ticker the market
                            // feed cannot quote (the Fidelity 401(k)'s `ONMX`) needs
                            // it too. It is used only when a holding has no live
                            // quote, and each sync re-bases the S&P 500 proxy.
                            if h.institution_price > Decimal::ZERO {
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

                        // Persist Plaid's institution_price for every holding with
                        // the S&P 500 (`SPY`) price at sync time: a holding the market
                        // feed cannot price (a 401(k) fund) is then shown as that
                        // baseline moved with the S&P 500 since the sync, as with a
                        // CSV upload (owner decision 2026-12-10).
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

/// Plaid's ids for one account, stored on the local account row so the sync
/// engine can label each transaction with its account.
#[cfg(feature = "server")]
struct PlaidAccountLink<'a> {
    plaid_account_id: &'a str,
    /// The local `plaid_items` row, when this token has one. Transactions tokens
    /// register one (the sync cursor's home); Investments tokens do not, so their
    /// accounts are linked by Plaid account id only and an existing item link is
    /// never cleared.
    plaid_item_id: Option<budget_domain::ids::PlaidItemId>,
    /// Every account mask at the same login (this Item), including this one.
    item_masks: &'a [&'a str],
}

/// Find the local account row for a Plaid account, or create it, and store
/// Plaid's ids on it. An existing row matches on institution plus mask, where
/// the masks agree when one ends with the other ([`masks_match`]): CSV-era rows
/// often carry 3 or 5 digits ("166", "85966") where Plaid reports the last 4
/// ("0166", "5966"). An already-linked row matches on its Plaid account id first.
#[cfg(feature = "server")]
async fn resolve_or_create_plaid_account(
    accounts: &dyn budget_domain::repositories::PlaidItemRepository,
    user_id: budget_domain::ids::UserId,
    institution: &str,
    mask: Option<&str>,
    account_type: budget_domain::enums::AccountType,
    link: PlaidAccountLink<'_>,
) -> Option<budget_domain::ids::AccountId> {
    use budget_domain::account::Account;
    use budget_domain::ids::AccountId;

    let clean_mask = mask.map(str::trim).filter(|m| !m.is_empty());
    let existing = accounts.list_accounts(user_id).await.ok()?;
    let already_linked = existing
        .iter()
        .find(|a| a.plaid_account_id.as_deref() == Some(link.plaid_account_id));
    let by_mask = || {
        let candidates: Vec<&Account> = existing
            .iter()
            .filter(|a| {
                a.plaid_account_id.is_none()
                    && a.institution_name
                        .as_deref()
                        .is_some_and(|x| x.eq_ignore_ascii_case(institution))
                    && match (a.account_mask.as_deref(), clean_mask) {
                        (Some(x), Some(y)) => mask_claims(x, y, link.item_masks),
                        (None, None) => true,
                        _ => false,
                    }
            })
            .collect();
        // An exact mask wins; otherwise only an unambiguous match is reused (a
        // new row is safer than attaching Plaid's ids to the wrong account).
        let exact: Vec<&Account> = candidates
            .iter()
            .copied()
            .filter(|a| a.account_mask.as_deref().map(str::trim) == clean_mask)
            .collect();
        match (exact.as_slice(), candidates.as_slice()) {
            ([one], _) | ([], [one]) => Some(*one),
            _ => None,
        }
    };

    if let Some(found) = already_linked.or_else(by_mask) {
        let item_changed = link
            .plaid_item_id
            .is_some_and(|id| found.plaid_item_id != Some(id));
        if found.plaid_account_id.as_deref() != Some(link.plaid_account_id) || item_changed {
            let mut linked = found.clone();
            linked.plaid_account_id = Some(link.plaid_account_id.to_owned());
            if let Some(id) = link.plaid_item_id {
                linked.plaid_item_id = Some(id);
            }
            accounts.save_account(&linked, None).await.ok()?;
        }
        return Some(found.id);
    }

    let name = format_plaid_account_label(institution, "", clean_mask);
    let created = Account {
        id: AccountId::generate(),
        user_id,
        name,
        account_type,
        plaid_account_id: Some(link.plaid_account_id.to_owned()),
        plaid_item_id: link.plaid_item_id,
        institution_name: Some(institution.to_owned()),
        account_mask: clean_mask.map(str::to_owned),
    };
    accounts.save_account(&created, None).await.ok()?;
    Some(created.id)
}

/// Whether two account masks name the same account: equal, or one ends with the
/// other and the shorter has at least 3 digits. Brokerage CSVs show 3 to 5
/// digits ("166", "85966") while Plaid reports the last 4 ("0166", "5966").
/// The rule lives in the domain ([`budget_domain::account::masks_match`]) so
/// label-to-account resolution uses the same one.
#[must_use]
pub fn masks_match(a: &str, b: &str) -> bool {
    budget_domain::account::masks_match(a, b)
}

/// Whether the Plaid account with `plaid_mask` may take over the existing
/// account whose (CSV) mask is `existing_mask`. An equal mask always may. A
/// suffix match ([`masks_match`]) may only when no other account at the same
/// login (`item_masks`, the masks of every account in this Plaid Item) also
/// matches it: CSV "000" fits Plaid "0000", "2000" and "3000" alike, and
/// whichever Plaid listed first must not claim it by luck.
#[must_use]
pub fn mask_claims(existing_mask: &str, plaid_mask: &str, item_masks: &[&str]) -> bool {
    let (existing, plaid) = (existing_mask.trim(), plaid_mask.trim());
    if existing == plaid {
        return !existing.is_empty();
    }
    masks_match(existing, plaid)
        && item_masks
            .iter()
            .filter(|m| masks_match(existing, m))
            .count()
            <= 1
}

/// The existing account label (from CSV uploads, `"{institution} ••••{mask}"`)
/// that a Plaid account with `mask` at `institution` should update, when exactly
/// one label matches ([`mask_claims`]). `None` means "use Plaid's own label".
/// `item_masks` holds the masks of every account at the same login.
#[must_use]
pub fn match_existing_label<'a>(
    labels: impl Iterator<Item = &'a str>,
    institution: &str,
    mask: Option<&str>,
    item_masks: &[&str],
) -> Option<String> {
    let mask = mask.map(str::trim).filter(|m| !m.is_empty())?;
    let prefix = format!("{institution} ••••");
    let mut candidates: Vec<(&str, &str)> = labels
        .filter_map(|label| {
            let rest = label.strip_prefix(prefix.as_str())?;
            let label_mask = rest.split([' ', '—']).next().unwrap_or("");
            mask_claims(label_mask, mask, item_masks).then_some((label, label_mask))
        })
        .collect();
    candidates.sort_unstable();
    candidates.dedup();
    // An exact mask wins over a suffix match; otherwise only a single
    // candidate is trusted.
    let exact: Vec<&str> = candidates
        .iter()
        .filter(|(_, label_mask)| *label_mask == mask)
        .map(|(label, _)| *label)
        .collect();
    match (exact.as_slice(), candidates.as_slice()) {
        ([one], _) | ([], [(one, _)]) => Some((*one).to_owned()),
        _ => None,
    }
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
    // One row per Plaid institution, keyed by the table's unique
    // (user_id, provider, external_account_id) with `institution:{name}` as the
    // id. Every NOT NULL column (m0010) is supplied; `last_synced_at` moves only
    // on a healthy sync, so a login_required row keeps its last good time.
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        INSERT INTO external_sync_connections
            (id, user_id, provider, external_account_id, institution_name,
             account_label, account_type, status, error_message,
             last_synced_at, last_checked_at)
        VALUES ($1, $2, 'plaid', $3, $4, $4, 'institution', $5, $6,
                CASE WHEN $5 = 'connected' THEN NOW() END, NOW())
        ON CONFLICT (user_id, provider, external_account_id)
        DO UPDATE SET status = EXCLUDED.status,
                      error_message = EXCLUDED.error_message,
                      last_synced_at = COALESCE(EXCLUDED.last_synced_at,
                                                external_sync_connections.last_synced_at),
                      last_checked_at = NOW()
        ",
        vec![
            uuid::Uuid::new_v4().into(),
            user_id.value().into(),
            format!("institution:{institution_name}").into(),
            institution_name.into(),
            status.into(),
            last_error.map(str::to_owned).into(),
        ],
    );
    // A failed write must not fail the sync, but it must not vanish either:
    // a missing row is what makes /portfolio ask to re-authorize.
    if let Err(e) = db.execute(stmt).await {
        tracing::warn!(institution = institution_name, error = %e, "plaid: could not record connection status");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_refs_are_partitioned_by_ledger_and_portfolio_modes() {
        let refs = parse_plaid_token_refs(
            "bofa:transactions:plaid-access-bofa,morgan-stanley:investments:plaid-access-ms",
        );
        let ledger_only = budget_domain::DataSourceModes {
            ledger_plaid: true,
            portfolio_plaid: false,
        };
        let (synced, skipped) = partition_token_refs_by_modes(refs.clone(), ledger_only);
        assert_eq!(synced.len(), 1);
        assert_eq!(synced[0].product, PlaidTokenProduct::Transactions);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].product, PlaidTokenProduct::Investments);

        let (synced, skipped) =
            partition_token_refs_by_modes(refs, budget_domain::DataSourceModes::default());
        assert!(synced.is_empty());
        assert_eq!(skipped.len(), 2);
    }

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
    fn plaid_masks_match_csv_masks_of_three_to_five_digits() {
        assert!(masks_match("166", "0166"), "Schwab CSV shows 3 digits");
        assert!(masks_match("85966", "5966"), "Fidelity CSV shows 5 digits");
        assert!(masks_match("3329", "3329"));
        assert!(!masks_match("166", "0167"));
        assert!(!masks_match("66", "0166"), "2 digits is too weak to match");
        assert!(!masks_match("", "0166"));
    }

    #[test]
    fn a_plaid_account_reuses_its_csv_label_only_when_unambiguous() {
        let labels = [
            "Charles Schwab ••••166",
            "Charles Schwab ••••771",
            "Fidelity ••••85966 — S&P GLOBAL, INC 401K",
            "Morgan Stanley ••••3329",
        ];
        assert_eq!(
            match_existing_label(
                labels.iter().copied(),
                "Charles Schwab",
                Some("0166"),
                &["0166"]
            )
            .as_deref(),
            Some("Charles Schwab ••••166")
        );
        assert_eq!(
            match_existing_label(labels.iter().copied(), "Fidelity", Some("5966"), &["5966"])
                .as_deref(),
            Some("Fidelity ••••85966 — S&P GLOBAL, INC 401K")
        );
        assert_eq!(
            match_existing_label(
                labels.iter().copied(),
                "Morgan Stanley",
                Some("3329"),
                &["3329"]
            )
            .as_deref(),
            Some("Morgan Stanley ••••3329")
        );
        // Another institution's account never matches.
        assert_eq!(
            match_existing_label(
                labels.iter().copied(),
                "Bank of America",
                Some("0166"),
                &["0166"]
            ),
            None
        );
        // An exact mask wins over a suffix match.
        let twins = ["Charles Schwab ••••166", "Charles Schwab ••••2166"];
        assert_eq!(
            match_existing_label(
                twins.iter().copied(),
                "Charles Schwab",
                Some("2166"),
                &["2166"]
            )
            .as_deref(),
            Some("Charles Schwab ••••2166")
        );
        // Two suffix-only candidates: ambiguous, so Plaid's own label is used.
        let pair = ["Charles Schwab ••••166", "Charles Schwab ••••3166"];
        assert_eq!(
            match_existing_label(
                pair.iter().copied(),
                "Charles Schwab",
                Some("13166"),
                &["13166"]
            ),
            None
        );
        // No mask from Plaid: never guess.
        assert_eq!(
            match_existing_label(labels.iter().copied(), "Charles Schwab", None, &[]),
            None
        );
    }

    #[test]
    fn a_short_csv_mask_is_reused_only_when_one_account_at_the_login_fits_it() {
        // Plaid Sandbox: masks 0000, 2000, 3000 at one login all end in "000".
        let login = ["0000", "2000", "3000"];
        assert!(
            !mask_claims("000", "0000", &login),
            "three accounts fit 000"
        );
        assert!(!mask_claims("000", "2000", &login));
        assert!(
            mask_claims("000", "0000", &["0000", "1111"]),
            "only one fits"
        );
        assert!(
            mask_claims("2000", "2000", &login),
            "an equal mask always claims"
        );
        assert!(!mask_claims("", "", &login), "no mask never claims");
        let labels = ["Plaid Sandbox Bank ••••000"];
        assert_eq!(
            match_existing_label(
                labels.iter().copied(),
                "Plaid Sandbox Bank",
                Some("2000"),
                &login
            ),
            None,
            "the card must not take the checking account's label by listing order"
        );
        assert_eq!(
            match_existing_label(
                labels.iter().copied(),
                "Plaid Sandbox Bank",
                Some("0000"),
                &["0000", "1111"]
            )
            .as_deref(),
            Some("Plaid Sandbox Bank ••••000")
        );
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

/// Account records for Plaid accounts (`resolve_or_create_plaid_account`),
/// including Investments tokens, which have no local `plaid_items` row.
#[cfg(all(test, feature = "server"))]
mod account_link_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Mutex;

    use async_trait::async_trait;
    use budget_domain::account::Account;
    use budget_domain::account_snapshot::account_for_label;
    use budget_domain::enums::AccountType;
    use budget_domain::error::RepositoryError;
    use budget_domain::ids::{AccountId, PlaidItemId, UserId};
    use budget_domain::plaid_item::PlaidItem;
    use budget_domain::repositories::PlaidItemRepository;
    use budget_domain::uow::UnitOfWork;

    use super::{PlaidAccountLink, format_plaid_account_label, resolve_or_create_plaid_account};

    /// Accounts kept in memory; `save_account` inserts or replaces by id.
    #[derive(Default)]
    struct MemAccounts(Mutex<Vec<Account>>);

    #[async_trait]
    impl PlaidItemRepository for MemAccounts {
        async fn find_by_id(&self, _id: PlaidItemId) -> Result<Option<PlaidItem>, RepositoryError> {
            Ok(None)
        }
        async fn list_for_user(&self, _u: UserId) -> Result<Vec<PlaidItem>, RepositoryError> {
            Ok(vec![])
        }
        async fn get_sync_cursor(
            &self,
            _id: PlaidItemId,
        ) -> Result<Option<String>, RepositoryError> {
            Ok(None)
        }
        async fn update_sync_cursor(
            &self,
            _id: PlaidItemId,
            _c: &str,
            _uow: Option<&dyn UnitOfWork>,
        ) -> Result<(), RepositoryError> {
            Ok(())
        }
        async fn save(
            &self,
            _i: &PlaidItem,
            _u: Option<&dyn UnitOfWork>,
        ) -> Result<(), RepositoryError> {
            Ok(())
        }
        async fn list_accounts(&self, user_id: UserId) -> Result<Vec<Account>, RepositoryError> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a.user_id == user_id)
                .cloned()
                .collect())
        }
        async fn find_account(&self, id: AccountId) -> Result<Option<Account>, RepositoryError> {
            Ok(self.0.lock().unwrap().iter().find(|a| a.id == id).cloned())
        }
        async fn find_account_by_plaid_id(
            &self,
            p: &str,
        ) -> Result<Option<Account>, RepositoryError> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .iter()
                .find(|a| a.plaid_account_id.as_deref() == Some(p))
                .cloned())
        }
        async fn save_account(
            &self,
            a: &Account,
            _u: Option<&dyn UnitOfWork>,
        ) -> Result<(), RepositoryError> {
            let mut all = self.0.lock().unwrap();
            all.retain(|x| x.id != a.id);
            all.push(a.clone());
            Ok(())
        }
    }

    fn link(plaid_account_id: &str, item: Option<PlaidItemId>) -> PlaidAccountLink<'_> {
        PlaidAccountLink {
            plaid_account_id,
            plaid_item_id: item,
            item_masks: &["5207"],
        }
    }

    #[tokio::test]
    async fn an_investments_account_gets_a_record_its_holdings_label_resolves_to() {
        let repo = MemAccounts::default();
        let user = UserId::generate();
        let id = resolve_or_create_plaid_account(
            &repo,
            user,
            "Fidelity",
            Some("5207"),
            AccountType::Investment,
            link("plaid-acct-401k", None),
        )
        .await
        .expect("created");

        let all = repo.list_accounts(user).await.unwrap();
        assert_eq!(all.len(), 1);
        let rec = &all[0];
        assert_eq!(rec.id, id);
        assert_eq!(rec.account_type, AccountType::Investment);
        assert_eq!(rec.plaid_account_id.as_deref(), Some("plaid-acct-401k"));
        assert_eq!(
            rec.plaid_item_id, None,
            "Investments tokens have no plaid_items row"
        );

        // The holdings' label is what positions and snapshots carry; the goals
        // review links it to this record by that label.
        let label = format_plaid_account_label("Fidelity", "Ss Trgt Ret 2060 P", Some("5207"));
        assert_eq!(account_for_label(&label, &all).map(|a| a.id), Some(id));
    }

    #[tokio::test]
    async fn a_second_sync_reuses_the_record_and_keeps_an_existing_item_link() {
        let repo = MemAccounts::default();
        let user = UserId::generate();
        let item = PlaidItemId::generate();
        let first = resolve_or_create_plaid_account(
            &repo,
            user,
            "Fidelity",
            Some("5207"),
            AccountType::Investment,
            link("plaid-acct-401k", Some(item)),
        )
        .await
        .unwrap();
        let again = resolve_or_create_plaid_account(
            &repo,
            user,
            "Fidelity",
            Some("5207"),
            AccountType::Investment,
            link("plaid-acct-401k", None),
        )
        .await
        .unwrap();

        assert_eq!(first, again);
        let all = repo.list_accounts(user).await.unwrap();
        assert_eq!(all.len(), 1, "no duplicate record");
        assert_eq!(
            all[0].plaid_item_id,
            Some(item),
            "None never clears an item link"
        );
    }
}
