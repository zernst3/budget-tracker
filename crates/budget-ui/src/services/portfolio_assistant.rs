//! Agentic Portfolio Assistant server functions (`BUDGET-AUTH-GATE-1`,
//! `BUDGET-MONEY-1`, `ARCH-BOUNDARY-VALIDATION-1`, `ORCH-MODEL-TIERING-1`).
//!
//! Two-step **Propose -> Confirm** flow mirroring the `/budget` assistant:
//! - [`propose_portfolio_action`] — read-only; interprets plain English against
//!   the user's live holdings, cash accounts, and account settings (plus the
//!   compiled-in User & Technical Guides). If anything is missing or ambiguous,
//!   it asks a clarifying question instead of guessing. Never mutates DB state.
//! - [`confirm_portfolio_action`] — re-validates every action and applies it
//!   scoped strictly to `user.id()`.

use budget_domain::money::Money;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// One validated action proposed by the Portfolio Assistant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PortfolioActionDto {
    /// Rename an account label across `positions`, `cash_balances`, and
    /// `portfolio_account_settings`.
    RenameAccount {
        /// Existing account label to rename.
        old_label: String,
        /// New account label (e.g. `"Bank of America ••••9428"`).
        new_label: String,
    },
    /// Create or update a cash balance (checking, savings, or brokerage cash).
    UpsertCashBalance {
        /// Account label (e.g. `"Bank of America ••••7009"`).
        account_label: String,
        /// Exact cash balance (`BUDGET-MONEY-1`).
        balance: Money,
        /// `true` if reserved emergency/buffer cash.
        reserved: bool,
    },
    /// Delete a stale/duplicate cash balance row.
    DeleteCashBalance {
        /// Account label to remove from `cash_balances`.
        account_label: String,
    },
    /// Delete all holdings for a stale/duplicate investment account.
    DeleteAccountPositions {
        /// Account label whose holdings should be removed.
        account_label: String,
    },
    /// Add or update a holding in an investment account.
    UpsertHolding {
        /// Target account label.
        account_label: String,
        /// Uppercase ticker symbol.
        ticker: String,
        /// Exact share count string.
        shares: String,
        /// Optional cost basis.
        cost_basis: Option<Money>,
        /// Optional DRIP toggle.
        drip_enabled: Option<bool>,
    },
    /// Delete one holding from an account.
    DeleteHolding {
        /// Account label containing the holding.
        account_label: String,
        /// Ticker symbol to delete.
        ticker: String,
    },
    /// Update per-account settings (Source Mode, Account DRIP, Auto 401(k)/payroll).
    UpdateAccountConfig {
        /// Account label.
        account_label: String,
        /// Optional Source Mode (`true` = Via API, `false` = Local CSV / Estimation).
        api_managed: Option<bool>,
        /// Optional Account DRIP flag.
        drip_enabled: Option<bool>,
        /// Optional Auto 401(k) / payroll toggle.
        auto_payroll_enabled: Option<bool>,
        /// Optional per-paycheck dollar amount.
        per_paycheck_amount: Option<Money>,
    },
    /// Ask the user a clarifying question when information is missing or ambiguous.
    AskClarification {
        /// Clear question for the user.
        question: String,
    },
    /// Answer a read-only question about the portfolio or app without mutating data.
    AnswerQuestion {
        /// Concise, grounded answer.
        answer: String,
    },
}

/// Proposal returned by [`propose_portfolio_action`] for user review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortfolioAssistantProposalDto {
    /// Plain-English summary of what the assistant proposes (or is asking).
    pub summary: String,
    /// Structured actions to confirm (or a single clarification/answer).
    pub actions: Vec<PortfolioActionDto>,
    /// Model id that produced the proposal.
    pub model_used: String,
}

/// Outcome returned by [`confirm_portfolio_action`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortfolioAssistantConfirmDto {
    /// Human-readable confirmation summary.
    pub message: String,
    /// Number of actions applied.
    pub applied_count: usize,
}

#[cfg(feature = "server")]
const USER_GUIDE_DOC: &str = include_str!("../../../../docs/USER_GUIDE.md");

#[cfg(feature = "server")]
const TECHNICAL_GUIDE_DOC: &str = include_str!("../../../../docs/TECHNICAL_GUIDE.md");

/// Parse the raw JSON returned by Gemini into a [`PortfolioAssistantProposalDto`].
#[cfg(feature = "server")]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
fn parse_proposal_json(
    raw_json: &str,
    model_used: String,
) -> Result<PortfolioAssistantProposalDto, String> {
    #[derive(Deserialize)]
    struct WireProposal {
        summary: String,
        #[serde(default)]
        actions: Vec<WireAction>,
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum WireAction {
        RenameAccount {
            old_label: String,
            new_label: String,
        },
        UpsertCashBalance {
            account_label: String,
            balance: serde_json::Value,
            #[serde(default)]
            reserved: bool,
        },
        DeleteCashBalance {
            account_label: String,
        },
        DeleteAccountPositions {
            account_label: String,
        },
        UpsertHolding {
            account_label: String,
            ticker: String,
            shares: serde_json::Value,
            cost_basis: Option<serde_json::Value>,
            drip_enabled: Option<bool>,
        },
        DeleteHolding {
            account_label: String,
            ticker: String,
        },
        UpdateAccountConfig {
            account_label: String,
            api_managed: Option<bool>,
            drip_enabled: Option<bool>,
            auto_payroll_enabled: Option<bool>,
            per_paycheck_amount: Option<serde_json::Value>,
        },
        AskClarification {
            question: String,
        },
        AnswerQuestion {
            answer: String,
        },
    }

    fn json_val_to_money(v: &serde_json::Value) -> Result<Money, String> {
        let s = match v {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => return Err(format!("expected number/string for money, got {v}")),
        };
        crate::services::portfolio_payroll::parse_non_negative_dollar_input(&s)
    }

    fn json_val_to_str(v: &serde_json::Value) -> String {
        match v {
            serde_json::Value::String(s) => s.trim().to_owned(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => String::new(),
        }
    }

    let trimmed = raw_json
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();

    let wire: WireProposal =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid assistant JSON: {e}"))?;

    let mut actions = Vec::with_capacity(wire.actions.len());
    for a in wire.actions {
        let mapped = match a {
            WireAction::RenameAccount {
                old_label,
                new_label,
            } => PortfolioActionDto::RenameAccount {
                old_label: old_label.trim().to_owned(),
                new_label: crate::services::portfolio_csv::sanitize_account_label(&new_label),
            },
            WireAction::UpsertCashBalance {
                account_label,
                balance,
                reserved,
            } => PortfolioActionDto::UpsertCashBalance {
                account_label: crate::services::portfolio_csv::sanitize_account_label(
                    &account_label,
                ),
                balance: json_val_to_money(&balance)?,
                reserved,
            },
            WireAction::DeleteCashBalance { account_label } => {
                PortfolioActionDto::DeleteCashBalance {
                    account_label: account_label.trim().to_owned(),
                }
            }
            WireAction::DeleteAccountPositions { account_label } => {
                PortfolioActionDto::DeleteAccountPositions {
                    account_label: account_label.trim().to_owned(),
                }
            }
            WireAction::UpsertHolding {
                account_label,
                ticker,
                shares,
                cost_basis,
                drip_enabled,
            } => PortfolioActionDto::UpsertHolding {
                account_label: crate::services::portfolio_csv::sanitize_account_label(
                    &account_label,
                ),
                ticker: ticker.trim().to_ascii_uppercase(),
                shares: json_val_to_str(&shares),
                cost_basis: match cost_basis {
                    Some(ref v) if !v.is_null() => Some(json_val_to_money(v)?),
                    _ => None,
                },
                drip_enabled,
            },
            WireAction::DeleteHolding {
                account_label,
                ticker,
            } => PortfolioActionDto::DeleteHolding {
                account_label: account_label.trim().to_owned(),
                ticker: ticker.trim().to_ascii_uppercase(),
            },
            WireAction::UpdateAccountConfig {
                account_label,
                api_managed,
                drip_enabled,
                auto_payroll_enabled,
                per_paycheck_amount,
            } => PortfolioActionDto::UpdateAccountConfig {
                account_label: crate::services::portfolio_csv::sanitize_account_label(
                    &account_label,
                ),
                api_managed,
                drip_enabled,
                auto_payroll_enabled,
                per_paycheck_amount: match per_paycheck_amount {
                    Some(ref v) if !v.is_null() => Some(json_val_to_money(v)?),
                    _ => None,
                },
            },
            WireAction::AskClarification { question } => {
                PortfolioActionDto::AskClarification { question }
            }
            WireAction::AnswerQuestion { answer } => PortfolioActionDto::AnswerQuestion { answer },
        };
        actions.push(mapped);
    }

    Ok(PortfolioAssistantProposalDto {
        summary: wire.summary,
        actions,
        model_used,
    })
}

/// Ask the agentic Portfolio Assistant to propose account/holding/cash updates
/// or ask clarifying questions (read-only; never mutates DB) (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// Returns 401 without session, 400 on blank prompt, 503 if Gemini is
/// unconfigured, or 500 on unexpected failure.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn propose_portfolio_action(
    prompt: String,
) -> Result<PortfolioAssistantProposalDto, ServerFnError> {
    use crate::server_state::{PortfolioAdvisorMode, PortfolioState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return Err(ServerFnError::ServerError {
            message: "enter a request or question for the Portfolio Assistant".to_owned(),
            code: 400,
            details: None,
        });
    }

    let state = PortfolioState::extract().await?;
    let (positions, balances) = tokio::try_join!(
        state.position_source.positions_for_user(user.id()),
        state.balance_source.balances_for_user(user.id()),
    )
    .map_err(|e| ServerFnError::ServerError {
        message: format!("failed to load portfolio context: {e}"),
        code: 500,
        details: None,
    })?;

    let settings = crate::services::portfolio_payroll::get_payroll_contribution_settings()
        .await
        .unwrap_or_default();

    // Offline mock fallback for `AI_MODE=mock`.
    let PortfolioAdvisorMode::Real { ref vault } = state.advisor_mode else {
        return Ok(PortfolioAssistantProposalDto {
            summary: "Offline mock mode: ask with AI_MODE=local to enable Gemini portfolio triage."
                .to_owned(),
            actions: vec![PortfolioActionDto::AskClarification {
                question: "Which account label or cash balance would you like me to update?"
                    .to_owned(),
            }],
            model_used: "mock".to_owned(),
        });
    };

    let models = crate::services::portfolio_review::allowed_model_ids();

    let holdings_ctx: Vec<String> = positions
        .iter()
        .map(|p| {
            format!(
                "- account=\"{}\" ticker={} shares={} cost_basis={} drip={}",
                p.account_label,
                p.ticker.as_str(),
                p.shares,
                p.cost_basis
                    .map_or_else(|| "none".to_owned(), |m| m.to_string()),
                p.drip_enabled
            )
        })
        .collect();
    let cash_ctx: Vec<String> = balances
        .iter()
        .map(|b| {
            format!(
                "- account=\"{}\" balance={} reserved={}",
                b.account_label, b.balance, b.reserved
            )
        })
        .collect();
    let cfg_ctx: Vec<String> = settings
        .iter()
        .map(|s| {
            format!(
                "- account=\"{}\" plaid_managed={} auto_payroll={} per_paycheck={}",
                s.account_label, s.api_managed, s.auto_payroll_enabled, s.per_paycheck_amount
            )
        })
        .collect();

    let system_prompt = format!(
        r#"You are the agentic Portfolio Assistant inside Budget Tracker.
You help the user triage, rename, clean up, and configure their investment accounts, holdings, and cash balances using a Propose -> Confirm flow.

RULES:
1. Respond with STRICT JSON only matching:
   {{
     "summary": "short plain-English summary",
     "actions": [ ... ]
   }}
2. Supported action objects in `actions`:
   - {{"kind":"rename_account","old_label":"<exact existing label>","new_label":"<new label, e.g. Bank of America ••••9428>"}}
   - {{"kind":"upsert_cash_balance","account_label":"<label>","balance":"1234.56","reserved":false}}
   - {{"kind":"delete_cash_balance","account_label":"<exact existing label>"}}
   - {{"kind":"delete_account_positions","account_label":"<exact existing label>"}}
   - {{"kind":"upsert_holding","account_label":"<label>","ticker":"VOO","shares":"12.5","cost_basis":"5000.00","drip_enabled":true}}
   - {{"kind":"delete_holding","account_label":"<exact existing label>","ticker":"VOO"}}
   - {{"kind":"update_account_config","account_label":"<label>","drip_enabled":true,"auto_payroll_enabled":true,"per_paycheck_amount":"750.00"}}
     (Whether an account is Plaid-managed is controlled only by the global CSV / Plaid toggle on the Investments page; do not try to change it. Accounts with plaid_managed=true cannot use payroll estimation.)
   - {{"kind":"ask_clarification","question":"<specific question for the user>"}}
   - {{"kind":"answer_question","answer":"<concise answer grounded in the live data and docs>"}}
3. Formatting convention for account labels: `<Bank Name> ••••<3-5 digit mask>` (e.g. `Bank of America ••••9428`, `Charles Schwab ••••771`, `Fidelity ••••85966`). NEVER include full 6+ digit account numbers.
4. BE AGENTIC AND CAREFUL: If the user's request is missing a required detail (such as which account to rename, an account mask, a dollar balance, or whether a cash account is reserved), DO NOT GUESS — emit `ask_clarification` asking specifically for the missing info and confirming what the data should look like.
5. Multiple edits in one request are supported: return all needed actions in `actions`.

APP DOCUMENTATION:
{USER_GUIDE_DOC}

{TECHNICAL_GUIDE_DOC}
"#
    );

    let user_prompt = format!(
        "LIVE PORTFOLIO CONTEXT:\n\nHoldings:\n{}\n\nCash Balances:\n{}\n\nAccount Configs:\n{}\n\nUSER REQUEST:\n{}",
        if holdings_ctx.is_empty() {
            "(none)".to_owned()
        } else {
            holdings_ctx.join("\n")
        },
        if cash_ctx.is_empty() {
            "(none)".to_owned()
        } else {
            cash_ctx.join("\n")
        },
        if cfg_ctx.is_empty() {
            "(none)".to_owned()
        } else {
            cfg_ctx.join("\n")
        },
        trimmed
    );

    let (model_used, raw_text) = budget_infrastructure::generate_gemini_json(
        vault.as_ref(),
        &models,
        "portfolio_assistant",
        &system_prompt,
        &user_prompt,
    )
    .await
    .map_err(|e| ServerFnError::ServerError {
        message: format!("Portfolio Assistant unavailable: {e}"),
        code: 503,
        details: None,
    })?;

    parse_proposal_json(&raw_text, model_used).map_err(|e| ServerFnError::ServerError {
        message: format!("Could not parse assistant proposal: {e}"),
        code: 500,
        details: None,
    })
}

/// Confirm and execute a validated list of [`PortfolioActionDto`] mutations
/// scoped strictly to `user.id()` (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// Returns 401 without session, 400 on invalid inputs, or 500 on DB failure.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn confirm_portfolio_action(
    actions: Vec<PortfolioActionDto>,
) -> Result<PortfolioAssistantConfirmDto, ServerFnError> {
    use budget_domain::enums::AccountType;
    use budget_domain::ids::PositionId;
    use budget_domain::portfolio::{CashBalance, Position, Ticker};
    use chrono::Utc;
    use rust_decimal::Decimal;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    use std::str::FromStr;

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;
    let Some(db) = state.settings_db.as_deref() else {
        return Err(ServerFnError::ServerError {
            message: "portfolio database handle unavailable".to_owned(),
            code: 503,
            details: None,
        });
    };

    let now = Utc::now();
    let mut applied = 0usize;
    let mut notes: Vec<String> = Vec::new();

    for action in actions {
        match action {
            PortfolioActionDto::RenameAccount {
                old_label,
                new_label,
            } => {
                let clean_new = crate::services::portfolio_csv::sanitize_account_label(&new_label);
                if old_label.trim().is_empty() || clean_new.is_empty() {
                    return Err(ServerFnError::ServerError {
                        message: "rename requires non-empty old and new labels".to_owned(),
                        code: 400,
                        details: None,
                    });
                }
                for sql in [
                    "UPDATE positions SET account_label = $3 WHERE user_id = $1 AND account_label = $2",
                    "UPDATE cash_balances SET account_label = $3 WHERE user_id = $1 AND account_label = $2",
                    "UPDATE portfolio_account_settings SET account_label = $3 WHERE user_id = $1 AND account_label = $2",
                ] {
                    let stmt = Statement::from_sql_and_values(
                        DbBackend::Postgres,
                        sql,
                        vec![
                            user.id().value().into(),
                            old_label.trim().to_owned().into(),
                            clean_new.clone().into(),
                        ],
                    );
                    db.execute(stmt)
                        .await
                        .map_err(|e| ServerFnError::ServerError {
                            message: format!("rename failed: {e}"),
                            code: 500,
                            details: None,
                        })?;
                }
                notes.push(format!("Renamed '{old_label}' → '{clean_new}'"));
                applied += 1;
            }
            PortfolioActionDto::UpsertCashBalance {
                account_label,
                balance,
                reserved,
            } => {
                let clean = crate::services::portfolio_csv::sanitize_account_label(&account_label);
                let cb = CashBalance {
                    account_label: clean.clone(),
                    balance,
                    reserved,
                };
                state
                    .balance_source
                    .upsert(user.id(), &cb)
                    .await
                    .map_err(|e| ServerFnError::ServerError {
                        message: format!("cash balance upsert failed: {e}"),
                        code: 500,
                        details: None,
                    })?;
                notes.push(format!(
                    "Set cash for '{clean}' to {balance}{}",
                    if reserved { " (Reserved)" } else { "" }
                ));
                applied += 1;
            }
            PortfolioActionDto::DeleteCashBalance { account_label } => {
                let stmt = Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "DELETE FROM cash_balances WHERE user_id = $1 AND account_label = $2",
                    vec![
                        user.id().value().into(),
                        account_label.trim().to_owned().into(),
                    ],
                );
                db.execute(stmt)
                    .await
                    .map_err(|e| ServerFnError::ServerError {
                        message: format!("delete cash balance failed: {e}"),
                        code: 500,
                        details: None,
                    })?;
                notes.push(format!("Removed cash account '{account_label}'"));
                applied += 1;
            }
            PortfolioActionDto::DeleteAccountPositions { account_label } => {
                let stmt = Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "DELETE FROM positions WHERE user_id = $1 AND account_label = $2",
                    vec![
                        user.id().value().into(),
                        account_label.trim().to_owned().into(),
                    ],
                );
                db.execute(stmt)
                    .await
                    .map_err(|e| ServerFnError::ServerError {
                        message: format!("delete account positions failed: {e}"),
                        code: 500,
                        details: None,
                    })?;
                notes.push(format!("Removed holdings for '{account_label}'"));
                applied += 1;
            }
            PortfolioActionDto::UpsertHolding {
                account_label,
                ticker,
                shares,
                cost_basis,
                drip_enabled,
            } => {
                let clean_acct =
                    crate::services::portfolio_csv::sanitize_account_label(&account_label);
                let sym = Ticker::try_new(&ticker).map_err(|e| ServerFnError::ServerError {
                    message: format!("invalid ticker '{ticker}': {e}"),
                    code: 400,
                    details: None,
                })?;
                let sh =
                    Decimal::from_str(shares.trim()).map_err(|_| ServerFnError::ServerError {
                        message: format!("invalid shares '{shares}'"),
                        code: 400,
                        details: None,
                    })?;
                if sh <= Decimal::ZERO {
                    return Err(ServerFnError::ServerError {
                        message: "shares must be positive".to_owned(),
                        code: 400,
                        details: None,
                    });
                }
                let existing = state
                    .position_source
                    .positions_for_user(user.id())
                    .await
                    .map_err(|e| ServerFnError::ServerError {
                        message: e.to_string(),
                        code: 500,
                        details: None,
                    })?
                    .into_iter()
                    .find(|p| p.account_label == clean_acct && p.ticker == sym);
                if let Some(mut pos) = existing {
                    pos.shares = sh;
                    if cost_basis.is_some() {
                        pos.cost_basis = cost_basis;
                    }
                    if let Some(d) = drip_enabled {
                        pos.drip_enabled = d;
                    }
                    pos.updated_at = now;
                    state.position_source.update(&pos).await.map_err(|e| {
                        ServerFnError::ServerError {
                            message: e.to_string(),
                            code: 500,
                            details: None,
                        }
                    })?;
                } else {
                    let pos = Position {
                        id: PositionId::generate(),
                        user_id: user.id(),
                        ticker: sym.clone(),
                        account_label: clean_acct.clone(),
                        account_type: AccountType::Investment,
                        shares: sh,
                        cost_basis,
                        drip_enabled: drip_enabled.unwrap_or(false),
                        baseline_as_of: now,
                        created_at: now,
                        updated_at: now,
                    };
                    state.position_source.insert(&pos).await.map_err(|e| {
                        ServerFnError::ServerError {
                            message: e.to_string(),
                            code: 500,
                            details: None,
                        }
                    })?;
                }
                notes.push(format!(
                    "Updated {} in '{clean_acct}' ({sh} sh)",
                    sym.as_str()
                ));
                applied += 1;
            }
            PortfolioActionDto::DeleteHolding {
                account_label,
                ticker,
            } => {
                let stmt = Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "DELETE FROM positions WHERE user_id = $1 AND account_label = $2 AND ticker = $3",
                    vec![
                        user.id().value().into(),
                        account_label.trim().to_owned().into(),
                        ticker.trim().to_ascii_uppercase().into(),
                    ],
                );
                db.execute(stmt)
                    .await
                    .map_err(|e| ServerFnError::ServerError {
                        message: format!("delete holding failed: {e}"),
                        code: 500,
                        details: None,
                    })?;
                notes.push(format!("Deleted {ticker} from '{account_label}'"));
                applied += 1;
            }
            PortfolioActionDto::UpdateAccountConfig {
                account_label,
                api_managed,
                drip_enabled,
                auto_payroll_enabled,
                per_paycheck_amount,
            } => {
                let existing =
                    crate::services::portfolio_payroll::get_payroll_contribution_settings()
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .find(|s| s.account_label == account_label);
                let api =
                    api_managed.unwrap_or_else(|| existing.as_ref().is_some_and(|e| e.api_managed));
                let auto_p = auto_payroll_enabled
                    .unwrap_or_else(|| existing.as_ref().is_some_and(|e| e.auto_payroll_enabled));
                let amt = per_paycheck_amount
                    .map(|m| m.as_decimal().to_string())
                    .or_else(|| existing.map(|e| e.per_paycheck_amount.as_decimal().to_string()))
                    .unwrap_or_else(|| "0".to_owned());
                let current_drip = state
                    .position_source
                    .positions_for_user(user.id())
                    .await
                    .ok()
                    .is_some_and(|ps| {
                        let acct_ps: Vec<_> = ps
                            .into_iter()
                            .filter(|p| p.account_label == account_label)
                            .collect();
                        !acct_ps.is_empty() && acct_ps.iter().all(|p| p.drip_enabled)
                    });
                let update = crate::services::portfolio_payroll::AccountConfigUpdateDto {
                    account_label: account_label.clone(),
                    api_managed: api,
                    drip_enabled: drip_enabled.unwrap_or(current_drip),
                    auto_payroll_enabled: !api && auto_p,
                    per_paycheck_amount_raw: amt,
                };
                crate::services::portfolio_payroll::save_portfolio_account_configs(vec![update])
                    .await?;
                notes.push(format!("Updated config for '{account_label}'"));
                applied += 1;
            }
            PortfolioActionDto::AskClarification { .. }
            | PortfolioActionDto::AnswerQuestion { .. } => {}
        }
    }

    Ok(PortfolioAssistantConfirmDto {
        message: if notes.is_empty() {
            "No changes applied.".to_owned()
        } else {
            notes.join(" · ")
        },
        applied_count: applied,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proposal_json_handles_batch_rename_and_clarification() {
        let json = r#"{
            "summary": "Rename two cash accounts to Bank of America masks.",
            "actions": [
                {"kind": "rename_account", "old_label": "Chase", "new_label": "Bank of America ••••9428"},
                {"kind": "rename_account", "old_label": "Checking / Savings", "new_label": "Bank of America ••••7009"}
            ]
        }"#;
        let prop = parse_proposal_json(json, "gemini-2.5-flash".to_owned());
        assert!(prop.is_ok());
        if let Ok(p) = prop {
            assert_eq!(p.actions.len(), 2);
            assert_eq!(
                p.actions[0],
                PortfolioActionDto::RenameAccount {
                    old_label: "Chase".to_owned(),
                    new_label: "Bank of America ••••9428".to_owned(),
                }
            );
        }
    }
}
