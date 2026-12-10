//! Per-account 401(k) / payroll contribution estimation (`BUDGET-AUTH-GATE-1`,
//! `BUDGET-MONEY-1`, `ARCH-BOUNDARY-VALIDATION-1`, `SPIRIT-OPTIMIZE-1`).
//!
//! Lets the user opt a single-holding investment account (such as a 401(k)) into
//! automatic per-paycheck contribution estimation: whenever a payroll paycheck
//! (`IncomeKind::Budgeted`) arrives, the configured dollar amount is divided by
//! the holding's current share price and reinvested into that holding's share
//! count.
//!
//! Two invariants guarantee zero double-counting:
//! 1. **Baseline upload bump:** Uploading a fresh brokerage CSV calls
//!    [`mark_account_baseline_synced`], advancing `last_applied_paycheck_date` to
//!    today so past paychecks already reflected in the CSV are never re-applied.
//! 2. **API superseding guard:** Once a brokerage API (`SnapTrade`) links an
//!    account, [`mark_account_api_managed`] sets `api_managed = true` and
//!    `auto_payroll_enabled = false`, disabling estimation permanently for that
//!    account because API ground truth supersedes uploaded/estimated holdings.

use budget_domain::money::Money;
use dioxus::prelude::*;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Per-account payroll contribution estimation setting returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayrollContributionSettingDto {
    /// Portfolio account label (matches `positions.account_label`).
    pub account_label: String,
    /// Whether automatic per-paycheck estimation is enabled.
    pub auto_payroll_enabled: bool,
    /// Assumed dollar contribution per payroll paycheck (`BUDGET-MONEY-1`).
    pub per_paycheck_amount: Money,
    /// Most recent paycheck date already reflected in this account's shares
    /// (`YYYY-MM-DD`), or `None` if no paycheck or baseline bump has been recorded.
    pub last_applied_paycheck_date: Option<String>,
    /// True when the account is EFFECTIVELY synced via a live API: Plaid sync has
    /// marked it AND the user's Portfolio Plaid mode is ON (m0015). Estimation is
    /// disabled so API ground truth is never double-counted.
    pub api_managed: bool,
}

/// One account row submitted by the single-table **Configurations** Save action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountConfigUpdateDto {
    /// Portfolio account label.
    pub account_label: String,
    /// Ignored by the server since m0015 (kept so the wire shape stays additive):
    /// the data source is the global Portfolio Plaid mode + Plaid sync's mark.
    pub api_managed: bool,
    /// Account-wide DRIP toggle (applied to all holdings in this account).
    pub drip_enabled: bool,
    /// Auto 401(k) / payroll contribution estimation toggle (forced `false` when
    /// `api_managed == true`).
    pub auto_payroll_enabled: bool,
    /// Per-paycheck dollar amount input string (e.g. `"750.00"`).
    pub per_paycheck_amount_raw: String,
}

/// Brokerage API connection health row surfaced on `/portfolio` so the user
/// immediately sees when an institution (e.g. Morgan Stanley or Fidelity) needs
/// re-authorization and can 1-click into re-auth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerageConnectionDto {
    /// Human institution / account label (e.g. `"Morgan Stanley ••••3329"`).
    pub institution_name: String,
    /// Sync provider (`"snaptrade"`).
    pub provider: String,
    /// `"connected"`, `"reauth_required"`, `"error"`, or `"not_linked"`.
    pub status: String,
    /// Optional human-readable error or reason why re-auth is needed.
    pub last_error: Option<String>,
    /// Last successful sync timestamp (RFC3339), if any.
    pub last_synced_at: Option<String>,
}

/// Outcome of clicking **Re-authorize** on a brokerage connection alert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReauthStartDto {
    /// Hosted OAuth / `SnapTrade` Portal URL to open in a new tab, when configured.
    pub auth_url: Option<String>,
    /// Human-readable status or setup instruction.
    pub message: String,
}

/// Summary of applying pending payroll paychecks to opted-in portfolio accounts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyPayrollResultDto {
    /// Number of accounts whose share count was updated.
    pub accounts_updated: usize,
    /// Total number of payroll paychecks applied across updated accounts.
    pub paychecks_applied: usize,
    /// Human-readable status notes per account.
    pub details: Vec<String>,
}

/// Pure exact-decimal share calculation for one reinvested payroll contribution
/// (`BUDGET-MONEY-1`).
///
/// Returns `None` if either `per_paycheck_amount` or `share_price` is zero or
/// negative. Rounds to 6 decimal places (standard fractional-share precision).
#[must_use]
pub fn compute_reinvested_shares(
    per_paycheck_amount: Money,
    share_price: Money,
) -> Option<Decimal> {
    if !per_paycheck_amount.is_positive() || !share_price.is_positive() {
        return None;
    }
    let dollars = per_paycheck_amount.as_decimal();
    let price = share_price.as_decimal();
    if price.is_zero() {
        return None;
    }
    Some((dollars / price).round_dp(6))
}

/// Parse a user-entered dollar amount (e.g. `"$750.00"`, `"1,250.50"`, `"0"`)
/// into a non-negative exact [`Money`] value (`ARCH-BOUNDARY-VALIDATION-1`).
///
/// # Errors
/// Returns a user-facing error message if the input is not a valid non-negative
/// dollar amount with at most 2 decimal places.
pub fn parse_non_negative_dollar_input(raw: &str) -> Result<Money, String> {
    let cleaned = raw.trim().trim_start_matches('$').replace(',', "");
    if cleaned.is_empty() {
        return Ok(Money::ZERO);
    }
    let dec: Decimal = cleaned
        .parse()
        .map_err(|_| format!("invalid dollar amount '{raw}'"))?;
    if dec.is_sign_negative() {
        return Err("per-paycheck amount cannot be negative".to_owned());
    }
    if dec.scale() > 2 {
        return Err("per-paycheck amount may have at most 2 decimal places".to_owned());
    }
    Ok(Money::from_decimal(dec).round_to_cents())
}

/// List all saved per-account payroll contribution settings for the authenticated
/// user (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// Returns `ServerFnError` (401) if unauthenticated, or 500 on database error.
#[allow(clippy::unused_async)]
#[server]
pub async fn get_payroll_contribution_settings()
-> Result<Vec<PayrollContributionSettingDto>, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;
    let Some(db) = state.settings_db.as_deref() else {
        return Ok(Vec::new());
    };

    load_settings_for_user(db, user.id())
        .await
        .map_err(|e| ServerFnError::ServerError {
            message: e,
            code: 500,
            details: None,
        })
}

/// Save or update a per-account 401(k) / payroll contribution estimation setting
/// (`BUDGET-AUTH-GATE-1`, `ARCH-BOUNDARY-VALIDATION-1`).
///
/// Rejects enabling estimation on an `api_managed` account so brokerage API sync
/// always supersedes manual estimation.
///
/// # Errors
/// Returns `ServerFnError` (401) if unauthenticated, 400 on invalid input or if
/// the account is `api_managed`, or 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn save_payroll_contribution_setting(
    account_label: String,
    auto_payroll_enabled: bool,
    per_paycheck_amount_raw: String,
) -> Result<PayrollContributionSettingDto, ServerFnError> {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;
    let Some(db) = state.settings_db.as_deref() else {
        return Err(ServerFnError::ServerError {
            message: "portfolio account settings database is unavailable".to_owned(),
            code: 503,
            details: None,
        });
    };

    let clean_label = crate::services::portfolio_csv::sanitize_account_label(&account_label);
    if clean_label.is_empty() {
        return Err(ServerFnError::ServerError {
            message: "account_label must not be empty".to_owned(),
            code: 400,
            details: None,
        });
    }

    let amount = parse_non_negative_dollar_input(&per_paycheck_amount_raw).map_err(|e| {
        ServerFnError::ServerError {
            message: e,
            code: 400,
            details: None,
        }
    })?;
    if auto_payroll_enabled && !amount.is_positive() {
        return Err(ServerFnError::ServerError {
            message: "enter a positive per-paycheck dollar amount to enable auto-estimation"
                .to_owned(),
            code: 400,
            details: None,
        });
    }

    // Check whether this account is already API-managed (brokerage API supersedes
    // manual estimation to prevent double-counting).
    let existing = load_settings_for_user(db, user.id())
        .await
        .map_err(|e| ServerFnError::ServerError {
            message: e,
            code: 500,
            details: None,
        })?
        .into_iter()
        .find(|s| s.account_label == clean_label);

    if let Some(ref ex) = existing
        && ex.api_managed
        && auto_payroll_enabled
    {
        return Err(ServerFnError::ServerError {
            message: "this account is API-managed; payroll estimation is disabled so live brokerage data is not double-counted".to_owned(),
            code: 400,
            details: None,
        });
    }

    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        INSERT INTO portfolio_account_settings (
            user_id,
            account_label,
            auto_payroll_enabled,
            per_paycheck_amount,
            updated_at
        )
        VALUES ($1, $2, $3, $4, NOW())
        ON CONFLICT (user_id, account_label) DO UPDATE SET
            auto_payroll_enabled = CASE
                WHEN $5 THEN false
                ELSE EXCLUDED.auto_payroll_enabled
            END,
            per_paycheck_amount = EXCLUDED.per_paycheck_amount,
            updated_at = NOW()
        ",
        vec![
            user.id().value().into(),
            clean_label.clone().into(),
            auto_payroll_enabled.into(),
            amount.as_decimal().into(),
            // Effective (mode-aware) API ownership, not the raw stored mark.
            existing.as_ref().is_some_and(|e| e.api_managed).into(),
        ],
    );
    db.execute(stmt)
        .await
        .map_err(|e| ServerFnError::ServerError {
            message: format!("failed to save payroll contribution setting: {e}"),
            code: 500,
            details: None,
        })?;

    let updated = load_settings_for_user(db, user.id())
        .await
        .map_err(|e| ServerFnError::ServerError {
            message: e,
            code: 500,
            details: None,
        })?
        .into_iter()
        .find(|s| s.account_label == clean_label)
        .unwrap_or(PayrollContributionSettingDto {
            account_label: clean_label,
            auto_payroll_enabled,
            per_paycheck_amount: amount,
            last_applied_paycheck_date: existing.and_then(|e| e.last_applied_paycheck_date),
            api_managed: false,
        });

    Ok(updated)
}

/// Save all account configuration rows from the `/portfolio` **Configurations**
/// table view in one action (`BUDGET-AUTH-GATE-1`, `ARCH-BOUNDARY-VALIDATION-1`).
///
/// Updates the account-wide DRIP flag and 401(k)/payroll contribution settings.
/// The data source (CSV / estimation vs Plaid) is the user's global Portfolio
/// Plaid mode (m0015) plus Plaid sync's per-account mark; the wire `api_managed`
/// field is ignored. For an account that is effectively API-managed,
/// `auto_payroll_enabled` is mechanically forced to `false` so live brokerage
/// data always supersedes manual estimation.
///
/// # Errors
/// Returns `ServerFnError` (401) if unauthenticated, 400 on invalid input, or
/// 500/503 on database failure.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn save_portfolio_account_configs(
    configs: Vec<AccountConfigUpdateDto>,
) -> Result<Vec<PayrollContributionSettingDto>, ServerFnError> {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;
    let Some(db) = state.settings_db.as_deref() else {
        return Err(ServerFnError::ServerError {
            message: "portfolio account settings database is unavailable".to_owned(),
            code: 503,
            details: None,
        });
    };

    // Which accounts are API-managed is decided by Plaid sync + the user's global
    // Portfolio Plaid mode (m0015), never by this per-row save: the wire
    // `api_managed` field is accepted for compatibility and ignored.
    let effective_api: std::collections::HashMap<String, bool> =
        load_settings_for_user(db, user.id())
            .await
            .map_err(|e| ServerFnError::ServerError {
                message: e,
                code: 500,
                details: None,
            })?
            .into_iter()
            .map(|s| (s.account_label, s.api_managed))
            .collect();

    // Validate all rows first before writing any mutations.
    let mut validated: Vec<(String, bool, bool, bool, Money)> = Vec::with_capacity(configs.len());
    for cfg in configs {
        let clean_label =
            crate::services::portfolio_csv::sanitize_account_label(&cfg.account_label);
        if clean_label.is_empty() {
            return Err(ServerFnError::ServerError {
                message: "account_label must not be empty".to_owned(),
                code: 400,
                details: None,
            });
        }
        let amount =
            parse_non_negative_dollar_input(&cfg.per_paycheck_amount_raw).map_err(|e| {
                ServerFnError::ServerError {
                    message: format!("{clean_label}: {e}"),
                    code: 400,
                    details: None,
                }
            })?;
        // Invariant: an API-managed account never runs local payroll estimation.
        let is_api = effective_api.get(&clean_label).copied().unwrap_or(false);
        let effective_payroll = if is_api {
            false
        } else {
            cfg.auto_payroll_enabled
        };
        if effective_payroll && !amount.is_positive() {
            return Err(ServerFnError::ServerError {
                message: format!(
                    "{clean_label}: enter a positive per-paycheck dollar amount to enable auto-estimation"
                ),
                code: 400,
                details: None,
            });
        }
        validated.push((
            clean_label,
            is_api,
            cfg.drip_enabled,
            effective_payroll,
            amount,
        ));
    }

    // Load user's positions once to apply account-wide DRIP updates.
    let positions = state
        .position_source
        .positions_for_user(user.id())
        .await
        .map_err(|e| ServerFnError::ServerError {
            message: format!("failed to load positions: {e}"),
            code: 500,
            details: None,
        })?;

    for (acct_label, _is_api, drip_enabled, auto_payroll_enabled, amount) in validated {
        // `api_managed` is NOT written here: Plaid sync owns that stored mark.
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            r"
            INSERT INTO portfolio_account_settings (
                user_id,
                account_label,
                auto_payroll_enabled,
                per_paycheck_amount,
                updated_at
            )
            VALUES ($1, $2, $3, $4, NOW())
            ON CONFLICT (user_id, account_label) DO UPDATE SET
                auto_payroll_enabled = EXCLUDED.auto_payroll_enabled,
                per_paycheck_amount = EXCLUDED.per_paycheck_amount,
                updated_at = NOW()
            ",
            vec![
                user.id().value().into(),
                acct_label.clone().into(),
                auto_payroll_enabled.into(),
                amount.as_decimal().into(),
            ],
        );
        db.execute(stmt)
            .await
            .map_err(|e| ServerFnError::ServerError {
                message: format!("failed to save config for '{acct_label}': {e}"),
                code: 500,
                details: None,
            })?;

        for pos in positions.iter().filter(|p| p.account_label == acct_label) {
            if pos.drip_enabled != drip_enabled {
                state
                    .position_source
                    .set_drip_enabled(user.id(), pos.id, drip_enabled)
                    .await
                    .map_err(|e| ServerFnError::ServerError {
                        message: format!("failed to update DRIP for '{acct_label}': {e}"),
                        code: 500,
                        details: None,
                    })?;
            }
        }
    }

    load_settings_for_user(db, user.id())
        .await
        .map_err(|e| ServerFnError::ServerError {
            message: e,
            code: 500,
            details: None,
        })
}

/// List brokerage API connection health for `/portfolio` (`BUDGET-AUTH-GATE-1`).
///
/// Combines rows from `external_sync_connections` (`provider = 'snaptrade'`)
/// with any `portfolio_account_settings` rows switched to `Via API`
/// (`api_managed = true`) that do not yet have a healthy connection row — so
/// any institution needing sign-in / re-authorization is immediately visible
/// with a 1-click Re-authorize action.
///
/// # Errors
/// Returns `ServerFnError` (401) if unauthenticated, or 500 on DB error.
#[allow(clippy::unused_async)]
#[server]
pub async fn get_brokerage_connections() -> Result<Vec<BrokerageConnectionDto>, ServerFnError> {
    use chrono::{DateTime, Utc};
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;
    let Some(db) = state.settings_db.as_deref() else {
        return Ok(Vec::new());
    };

    let mut out: Vec<BrokerageConnectionDto> = Vec::new();
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        SELECT institution_name, provider, status, error_message, last_synced_at
        FROM external_sync_connections
        WHERE user_id = $1 AND provider IN ('plaid', 'snaptrade')
        ORDER BY institution_name ASC
        ",
        vec![user.id().value().into()],
    );
    let rows = db.query_all(stmt).await.map_err(|e| {
        tracing::warn!(error = %e, "brokerage connections: query failed");
        ServerFnError::new("could not read connection health")
    })?;
    {
        for row in rows {
            let institution_name: String = row.try_get("", "institution_name").unwrap_or_default();
            let provider: String = row
                .try_get("", "provider")
                .unwrap_or_else(|_| "snaptrade".to_owned());
            let status: String = row
                .try_get("", "status")
                .unwrap_or_else(|_| "reauth_required".to_owned());
            let last_error: Option<String> = row.try_get("", "error_message").ok().flatten();
            let last_synced_at: Option<DateTime<Utc>> =
                row.try_get("", "last_synced_at").ok().flatten();
            if !institution_name.is_empty() {
                out.push(BrokerageConnectionDto {
                    institution_name,
                    provider,
                    status,
                    last_error,
                    last_synced_at: last_synced_at.map(|t| t.to_rfc3339()),
                });
            }
        }
    }

    // Also surface any account toggled to `Via API` (`api_managed = true`) that
    // no connection covers. Plaid records one row per institution ("Fidelity"),
    // not per account ("Fidelity ••••5207 — …"), so an account at an institution
    // with a Plaid row is covered: its health is that row's (listed above).
    let plaid_institutions: Vec<String> = out
        .iter()
        .filter(|c| c.provider == "plaid")
        .map(|c| c.institution_name.clone())
        .collect();
    if let Ok(settings) = load_settings_for_user(db, user.id()).await {
        for s in settings.into_iter().filter(|s| s.api_managed) {
            let already_listed = out
                .iter()
                .any(|c| c.institution_name.eq_ignore_ascii_case(&s.account_label))
                || covered_by_plaid(&s.account_label, &plaid_institutions);
            if !already_listed {
                out.push(BrokerageConnectionDto {
                    institution_name: s.account_label,
                    provider: "snaptrade".to_owned(),
                    status: "reauth_required".to_owned(),
                    last_error: Some(
                        "Account is set to Via API but not yet authorized — click Re-authorize to connect."
                            .to_owned(),
                    ),
                    last_synced_at: None,
                });
            }
        }
    }

    Ok(out)
}

/// Whether `institution_name` has a Plaid connection row for `user_id`.
#[cfg(feature = "server")]
async fn is_plaid_institution(user_id: budget_domain::ids::UserId, institution_name: &str) -> bool {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    use crate::server_state::PortfolioState;

    let Ok(state) = PortfolioState::extract().await else {
        return false;
    };
    let Some(db) = state.settings_db.as_deref() else {
        return false;
    };
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        SELECT 1 FROM external_sync_connections
        WHERE user_id = $1 AND provider = 'plaid' AND institution_name = $2
        LIMIT 1
        ",
        vec![user_id.value().into(), institution_name.to_owned().into()],
    );
    matches!(db.query_one(stmt).await, Ok(Some(_)))
}

/// Whether `account_label` (`"{institution} ••••{mask}…"`) belongs to an
/// institution with a Plaid connection row.
#[must_use]
pub fn covered_by_plaid(account_label: &str, plaid_institutions: &[String]) -> bool {
    plaid_institutions.iter().any(|inst| {
        account_label
            .strip_prefix(inst.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    })
}

/// Start a 1-click `SnapTrade` brokerage re-authorization flow for
/// `institution_name` (`BUDGET-AUTH-GATE-1`).
///
/// When `SNAPTRADE_CLIENT_ID` and `SNAPTRADE_CONSUMER_KEY` are configured in
/// `.env`, returns the `SnapTrade` Connection Portal URL to open in a new tab;
/// otherwise returns a clear setup note explaining which env vars to add.
///
/// # Errors
/// Returns `ServerFnError` (401) if unauthenticated.
#[allow(clippy::unused_async)]
#[server]
pub async fn start_brokerage_reauth(
    institution_name: String,
) -> Result<ReauthStartDto, ServerFnError> {
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    // A Plaid connection is repaired with Plaid Link's update mode, which keeps
    // the same Item and token (no new Item); this server cannot open Link itself.
    if is_plaid_institution(user.id(), &institution_name).await {
        return Ok(ReauthStartDto {
            auth_url: None,
            message: format!(
                "{institution_name} syncs through Plaid. To sign in again, run Plaid Link in \
                 update mode for its existing connection (docs/PLAID_TOKEN_RUNBOOK.md, Phase 3). \
                 It keeps the same token and uses no new Item; then click Sync Plaid."
            ),
        });
    }
    let client_id = std::env::var("SNAPTRADE_CLIENT_ID")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let consumer_key = std::env::var("SNAPTRADE_CONSUMER_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let portal_url = std::env::var("SNAPTRADE_PORTAL_URL")
        .ok()
        .filter(|v| !v.trim().is_empty());

    if let (Some(_cid), Some(_ck)) = (client_id, consumer_key) {
        if let Some(url) = portal_url {
            return Ok(ReauthStartDto {
                auth_url: Some(url),
                message: format!(
                    "Opening SnapTrade re-authorization portal for {institution_name}…"
                ),
            });
        }
        return Ok(ReauthStartDto {
            auth_url: Some("https://app.snaptrade.com/".to_owned()),
            message: format!(
                "SnapTrade keys detected — complete 2FA sign-in for {institution_name} in the new tab, then click Refresh Prices."
            ),
        });
    }

    Ok(ReauthStartDto {
        auth_url: None,
        message: format!(
            "To enable 1-click re-authorization for {institution_name}, add SNAPTRADE_CLIENT_ID and SNAPTRADE_CONSUMER_KEY to .env (or switch the account back to Local CSV / Estimation in Configurations)."
        ),
    })
}

/// Apply any unapplied settled payroll paychecks (`IncomeKind::Budgeted`) to
/// opted-in single-holding portfolio accounts (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// Returns `ServerFnError` (401) if unauthenticated, or 500 on failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn apply_pending_payroll_contributions() -> Result<ApplyPayrollResultDto, ServerFnError> {
    use crate::server_state::{MonthViewState, PortfolioState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let month_view = MonthViewState::extract().await?;
    let portfolio = PortfolioState::extract().await?;

    apply_pending_payroll_contributions_for_user(user.id(), &month_view, &portfolio)
        .await
        .map_err(|e| ServerFnError::ServerError {
            message: e,
            code: 500,
            details: None,
        })
}

/// Account labels that are EFFECTIVELY API-managed right now (Plaid has marked
/// them AND Portfolio Plaid mode is ON, m0015). CSV / manual holding writes to these
/// accounts are refused so local edits never fight Plaid. Empty when the settings
/// store is not mounted.
///
/// # Errors
/// Returns a message when the settings or modes cannot be read (callers surface it
/// as HTTP 500 rather than silently allowing an overwrite).
#[cfg(feature = "server")]
pub(crate) async fn effective_api_managed_labels(
    db: Option<&sea_orm::DatabaseConnection>,
    user_id: budget_domain::ids::UserId,
) -> Result<std::collections::HashSet<String>, String> {
    let Some(db) = db else {
        return Ok(std::collections::HashSet::new());
    };
    Ok(load_settings_for_user(db, user_id)
        .await?
        .into_iter()
        .filter(|s| s.api_managed)
        .map(|s| s.account_label)
        .collect())
}

/// Human message for a refused CSV / manual write to a Plaid-owned account.
#[must_use]
pub fn plaid_owned_account_message(label: &str) -> String {
    format!(
        "{label} is synced by Plaid (Portfolio Plaid mode is on), so CSV/manual holdings \
         changes are skipped. Switch the Portfolio data source to CSV to edit it locally."
    )
}

#[cfg(feature = "server")]
pub(crate) async fn load_settings_for_user(
    db: &sea_orm::DatabaseConnection,
    user_id: budget_domain::ids::UserId,
) -> Result<Vec<PayrollContributionSettingDto>, String> {
    use chrono::NaiveDate;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        SELECT account_label,
               auto_payroll_enabled,
               per_paycheck_amount,
               last_applied_paycheck_date,
               api_managed
        FROM portfolio_account_settings
        WHERE user_id = $1
        ORDER BY account_label ASC
        ",
        vec![user_id.value().into()],
    );

    let rows = db
        .query_all(stmt)
        .await
        .map_err(|e| format!("failed to query portfolio_account_settings: {e}"))?;
    // The stored per-account `api_managed` mark is owned by Plaid sync; it only
    // takes effect while Portfolio Plaid mode is ON (m0015). With the mode OFF every
    // account is CSV / estimation, without destroying the stored mark.
    let modes = crate::services::data_source::load_modes(user_id)
        .await
        .map_err(|e| format!("failed to read data-source modes: {e}"))?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let account_label: String = row
            .try_get("", "account_label")
            .map_err(|e| format!("decode account_label: {e}"))?;
        let auto_payroll_enabled: bool = row
            .try_get("", "auto_payroll_enabled")
            .map_err(|e| format!("decode auto_payroll_enabled: {e}"))?;
        let amount_dec: Decimal = row
            .try_get("", "per_paycheck_amount")
            .map_err(|e| format!("decode per_paycheck_amount: {e}"))?;
        let last_date: Option<NaiveDate> = row
            .try_get("", "last_applied_paycheck_date")
            .map_err(|e| format!("decode last_applied_paycheck_date: {e}"))?;
        let stored_api_managed: bool = row
            .try_get("", "api_managed")
            .map_err(|e| format!("decode api_managed: {e}"))?;
        let api_managed = modes.effective_api_managed(stored_api_managed);

        let per_paycheck_amount = Money::from_decimal(amount_dec).round_to_cents();
        out.push(PayrollContributionSettingDto {
            account_label,
            auto_payroll_enabled,
            per_paycheck_amount,
            last_applied_paycheck_date: last_date.map(|d| d.format("%Y-%m-%d").to_string()),
            api_managed,
        });
    }
    Ok(out)
}

/// Bump `last_applied_paycheck_date` when a fresh CSV baseline is uploaded for
/// `account_label` so prior paychecks already reflected in the CSV are never
/// re-applied on top of the new baseline.
#[cfg(feature = "server")]
pub(crate) async fn mark_account_baseline_synced(
    db: &sea_orm::DatabaseConnection,
    user_id: budget_domain::ids::UserId,
    account_label: &str,
    today: chrono::NaiveDate,
) {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        UPDATE portfolio_account_settings
        SET last_applied_paycheck_date = GREATEST(
                COALESCE(last_applied_paycheck_date, $3),
                $3
            ),
            updated_at = NOW()
        WHERE user_id = $1 AND account_label = $2
        ",
        vec![
            user_id.value().into(),
            account_label.to_owned().into(),
            today.into(),
        ],
    );
    if let Err(e) = db.execute(stmt).await {
        tracing::warn!(
            account_label,
            "failed to bump last_applied_paycheck_date after baseline upload: {e}"
        );
    }
}

/// Mark an account as API-managed (e.g. once linked to `SnapTrade`) so live API
/// holdings supersede CSV/estimated values and payroll estimation is disabled.
#[cfg(feature = "server")]
#[allow(dead_code)]
pub(crate) async fn mark_account_api_managed(
    db: &sea_orm::DatabaseConnection,
    user_id: budget_domain::ids::UserId,
    account_label: &str,
) -> Result<(), String> {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        INSERT INTO portfolio_account_settings (
            user_id,
            account_label,
            auto_payroll_enabled,
            per_paycheck_amount,
            api_managed,
            updated_at
        )
        VALUES ($1, $2, false, 0, true, NOW())
        ON CONFLICT (user_id, account_label) DO UPDATE SET
            api_managed = true,
            auto_payroll_enabled = false,
            updated_at = NOW()
        ",
        vec![user_id.value().into(), account_label.to_owned().into()],
    );
    db.execute(stmt)
        .await
        .map(|_| ())
        .map_err(|e| format!("failed to mark account API-managed: {e}"))
}

/// Apply all unapplied settled `IncomeKind::Budgeted` paychecks for `user_id` to
/// opted-in single-holding portfolio accounts.
///
/// Called both automatically after a `BudgetedIncome` paycheck is triaged and
/// on-demand via the "Sync Paychecks" button on `/portfolio`.
#[cfg(feature = "server")]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub(crate) async fn apply_pending_payroll_contributions_for_user(
    user_id: budget_domain::ids::UserId,
    month_view: &crate::server_state::MonthViewState,
    portfolio: &crate::server_state::PortfolioState,
) -> Result<ApplyPayrollResultDto, String> {
    use std::collections::BTreeMap;

    use budget_domain::enums::{IncomeKind, TransactionStatus};
    use budget_domain::portfolio::Position;
    use chrono::NaiveDate;
    use futures::future::try_join_all;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    let Some(db) = portfolio.settings_db.as_deref() else {
        return Ok(ApplyPayrollResultDto {
            accounts_updated: 0,
            paychecks_applied: 0,
            details: Vec::new(),
        });
    };

    let settings: Vec<PayrollContributionSettingDto> = load_settings_for_user(db, user_id)
        .await?
        .into_iter()
        .filter(|s| s.auto_payroll_enabled && !s.api_managed && s.per_paycheck_amount.is_positive())
        .collect();

    if settings.is_empty() {
        return Ok(ApplyPayrollResultDto {
            accounts_updated: 0,
            paychecks_applied: 0,
            details: Vec::new(),
        });
    }

    // Load all positions once and group by account_label.
    let positions = portfolio
        .position_source
        .positions_for_user(user_id)
        .await
        .map_err(|e| format!("load positions: {e}"))?;
    let mut by_account: BTreeMap<String, Vec<Position>> = BTreeMap::new();
    for pos in positions {
        by_account
            .entry(pos.account_label.clone())
            .or_default()
            .push(pos);
    }

    // Load all settled budgeted-income paychecks concurrently across the user's
    // months (`SPIRIT-OPTIMIZE-1`: no N+1 sequential awaits).
    let months = month_view
        .months
        .list_for_user(user_id)
        .await
        .map_err(|e| format!("list months: {e}"))?;
    let txns_per_month = try_join_all(
        months
            .iter()
            .map(|m| month_view.transactions.list_for_month(m.id)),
    )
    .await
    .map_err(|e| format!("load month transactions: {e}"))?;

    let mut paycheck_dates: Vec<NaiveDate> = txns_per_month
        .into_iter()
        .flatten()
        .filter(|t| {
            t.status == TransactionStatus::Settled && t.income_kind == Some(IncomeKind::Budgeted)
        })
        .map(|t| t.date)
        .collect();
    paycheck_dates.sort_unstable();

    let mut accounts_updated = 0usize;
    let mut paychecks_applied = 0usize;
    let mut details = Vec::new();

    for setting in settings {
        let Some(acct_positions) = by_account.get(&setting.account_label) else {
            details.push(format!(
                "{}: skipped (no holdings found in account)",
                setting.account_label
            ));
            continue;
        };
        if acct_positions.len() != 1 {
            details.push(format!(
                "{}: skipped (auto-reinvest requires exactly 1 holding, found {})",
                setting.account_label,
                acct_positions.len()
            ));
            continue;
        }

        let mut pos = acct_positions[0].clone();
        let cutoff = setting
            .last_applied_paycheck_date
            .as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
            .unwrap_or_else(|| pos.updated_at.date_naive());

        let new_paychecks: Vec<NaiveDate> = paycheck_dates
            .iter()
            .copied()
            .filter(|d| *d > cutoff)
            .collect();

        if new_paychecks.is_empty() {
            continue;
        }

        let quote = portfolio
            .market
            .quote(&pos.ticker)
            .await
            .map_err(|e| format!("quote {}: {e}", pos.ticker))?;
        let Some(quote) = quote else {
            details.push(format!(
                "{} ({}): skipped (no live share price available)",
                setting.account_label, pos.ticker
            ));
            continue;
        };
        let Some(shares_per_paycheck) =
            compute_reinvested_shares(setting.per_paycheck_amount, quote.price)
        else {
            details.push(format!(
                "{} ({}): skipped (non-positive quote price)",
                setting.account_label, pos.ticker
            ));
            continue;
        };

        let count = new_paychecks.len();
        let count_i64 = i64::try_from(count).unwrap_or(i64::MAX);
        let added_shares = (shares_per_paycheck * Decimal::from(count_i64)).round_dp(6);
        let added_dollars = Money::from_decimal(
            setting.per_paycheck_amount.as_decimal() * Decimal::from(count_i64),
        )
        .round_to_cents();
        let latest_date = *new_paychecks.last().unwrap_or(&cutoff);

        pos.shares += added_shares;
        if let Some(cb) = pos.cost_basis {
            pos.cost_basis = Some(cb + added_dollars);
        }
        pos.updated_at = chrono::Utc::now();

        portfolio
            .position_source
            .update(&pos)
            .await
            .map_err(|e| format!("update position {}: {e}", pos.ticker))?;

        let bump_stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            r"
            UPDATE portfolio_account_settings
            SET last_applied_paycheck_date = $3,
                updated_at = NOW()
            WHERE user_id = $1 AND account_label = $2
            ",
            vec![
                user_id.value().into(),
                setting.account_label.clone().into(),
                latest_date.into(),
            ],
        );
        db.execute(bump_stmt)
            .await
            .map_err(|e| format!("update last_applied_paycheck_date: {e}"))?;

        accounts_updated += 1;
        paychecks_applied += count;
        details.push(format!(
            "{} ({}): +{added_shares} sh from {count} paycheck{} ({added_dollars} @ {}/sh)",
            setting.account_label,
            pos.ticker,
            if count == 1 { "" } else { "s" },
            quote.price,
        ));
    }

    Ok(ApplyPayrollResultDto {
        accounts_updated,
        paychecks_applied,
        details,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plaid_covers_every_account_at_its_institution() {
        let plaid = vec!["Fidelity".to_owned(), "Charles Schwab".to_owned()];
        assert!(covered_by_plaid(
            "Fidelity ••••5207 — S&P GLOBAL, INC 401K",
            &plaid
        ));
        assert!(covered_by_plaid("Charles Schwab ••••771", &plaid));
        assert!(!covered_by_plaid("Morgan Stanley ••••3329", &plaid));
        // A different institution that merely starts with the same letters is not.
        assert!(!covered_by_plaid("FidelityX ••••1", &plaid));
    }

    #[test]
    fn compute_reinvested_shares_uses_exact_decimal_rounding() {
        // $750.00 / $125.00 = 6.000000 shares
        let shares =
            compute_reinvested_shares(Money::from_minor(75_000), Money::from_minor(12_500));
        assert_eq!(shares, Some(Decimal::new(6, 0)));

        // $500.00 / $33.33 = 15.001500... -> 15.001500
        let frac = compute_reinvested_shares(Money::from_minor(50_000), Money::from_minor(3_333));
        assert_eq!(frac.map(|d| d.to_string()), Some("15.001500".to_owned()));
    }

    #[test]
    fn compute_reinvested_shares_rejects_zero_or_negative() {
        assert_eq!(
            compute_reinvested_shares(Money::ZERO, Money::from_minor(10_000)),
            None
        );
        assert_eq!(
            compute_reinvested_shares(Money::from_minor(-100), Money::from_minor(10_000)),
            None
        );
        assert_eq!(
            compute_reinvested_shares(Money::from_minor(10_000), Money::ZERO),
            None
        );
    }

    #[test]
    fn parse_non_negative_dollar_input_handles_currency_formatting() {
        assert_eq!(
            parse_non_negative_dollar_input("$1,250.50"),
            Ok(Money::from_minor(125_050))
        );
        assert_eq!(
            parse_non_negative_dollar_input("750"),
            Ok(Money::from_minor(75_000))
        );
        assert_eq!(parse_non_negative_dollar_input(""), Ok(Money::ZERO));
        assert!(parse_non_negative_dollar_input("-50").is_err());
        assert!(parse_non_negative_dollar_input("12.345").is_err());
    }
}
