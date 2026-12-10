//! Natural-language Budget Assistant server functions (`BUDGET-AUTH-GATE-1`,
//! `BUDGET-MONEY-1`, `BUDGET-FUND-EARMARK-1`, `BUDGET-SETTLE-ON-MATCH-1`).
//!
//! Two-step **Propose -> 1-click Confirm** flow:
//!   - [`propose_budget_action`] — read-only; interprets plain English against
//!     the user's real categories, funds, open placeholders, and recent settled
//!     charges using Gemini (or offline heuristics under `AI_MODE=mock`). Never
//!     mutates database state.
//!   - [`confirm_budget_action`] — re-validates every ID, amount, and ownership
//!     bound against the authenticated user and executes through the real domain
//!     services (`FundService`, `ExpectedExpenseService`, `MonthLifecycleService`).

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
#[cfg(feature = "server")]
use std::fmt::Write as _;

use budget_domain::Money;

/// One pending/expected expense item inside a batch assistant proposal
/// (`ARCH-API-DTOS-1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPlaceholderItemDto {
    /// ISO `YYYY-MM-DD` date.
    pub date: String,
    /// Positive exact amount (`Money`).
    pub amount: Money,
    /// Scrubbed merchant/item description.
    pub description: String,
    /// Category id (UUID string).
    pub category_id: String,
    /// Display name of the category for human review.
    pub category_name: String,
    /// Optional free-text comment.
    pub comment: Option<String>,
}

/// One validated budget action proposed by the assistant (WASM-clean wire DTO).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BudgetActionDto {
    /// Reserve a planned upcoming expense as `status='expected'`.
    CreateExpectedPlaceholder {
        /// ISO `YYYY-MM-DD` date.
        date: String,
        /// Positive exact amount (`Money`).
        amount: Money,
        /// Scrubbed description.
        description: String,
        /// Category id (UUID string).
        category_id: String,
        /// Display name of the category for human review.
        category_name: String,
        /// Optional free-text comment.
        comment: Option<String>,
    },
    /// Reserve a batch of pending/unposted expenses (e.g., pasted from Bank of
    /// America or Synchrony web tables) as `status='expected'` in one click.
    CreateExpectedPlaceholders {
        /// Validated pending expenses to add.
        items: Vec<PendingPlaceholderItemDto>,
    },
    /// Record a large purchase financed from a buffer fund and repaid over N
    /// monthly installments (`SPEC §4.9` D7).
    RecordLargePurchaseSpread {
        /// ISO `YYYY-MM-DD` purchase date.
        date: String,
        /// Positive exact total price (`Money`).
        amount: Money,
        /// Scrubbed description.
        description: String,
        /// Buffer fund id (UUID string).
        fund_id: String,
        /// Display name of the buffer fund.
        fund_name: String,
        /// Number of compulsory monthly installments (`2..=24`).
        months: i32,
    },
    /// Contribute money from rolling Other into a savings/buffer fund
    /// (`BUDGET-FUND-EARMARK-1`).
    ContributeToFund {
        /// ISO `YYYY-MM-DD` contribution date.
        date: String,
        /// Positive exact contribution (`Money`).
        amount: Money,
        /// Target fund id (UUID string).
        fund_id: String,
        /// Display name of the target fund.
        fund_name: String,
    },
    /// Create a new `$0.00`-balance surplus savings fund.
    CreateSavingsFund {
        /// Display name for the new fund.
        name: String,
    },
    /// Match an open `expected` placeholder to a settled transaction
    /// (`BUDGET-SETTLE-ON-MATCH-1`).
    MatchPlaceholder {
        /// Open expected placeholder transaction id.
        placeholder_id: String,
        /// Description of the placeholder (for review display).
        placeholder_desc: String,
        /// Settled transaction id.
        real_transaction_id: String,
        /// Description of the settled transaction (for review display).
        real_desc: String,
    },
    /// Record a manual settled (`status='settled'`) expense so it counts in
    /// both Actual (Closed Only) and Committed immediately.
    CreateSettledTransaction {
        /// ISO `YYYY-MM-DD` date.
        date: String,
        /// Positive expense magnitude.
        amount: Money,
        /// Merchant/item description.
        description: String,
        /// Category id.
        category_id: String,
        /// Category display name for preview.
        category_name: String,
        /// Optional comment.
        comment: Option<String>,
    },
    /// Delete a user-owned non-rollover transaction in an open month.
    DeleteTransaction {
        /// Target transaction id.
        transaction_id: String,
        /// Description shown in confirmation preview.
        description: String,
        /// Signed amount shown in confirmation preview.
        amount: Money,
    },
    /// Direct plain-English answer grounded in embedded documentation + live context.
    AnswerQuestion {
        /// Answer text.
        answer: String,
    },
    /// Assistant could not safely construct a mutation and asks for clarity.
    Clarify {
        /// Plain-English clarification message.
        question: String,
    },
}

/// Proposal returned by [`propose_budget_action`] for user review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantProposalDto {
    /// Plain-English summary of what Confirm will do.
    pub summary: String,
    /// Structured action to confirm (or `Clarify`).
    pub action: BudgetActionDto,
    /// Model id used (`"mock-heuristic"` under `AI_MODE=mock`).
    pub model_used: String,
}

/// Outcome returned by [`confirm_budget_action`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantConfirmResultDto {
    /// Human-readable confirmation message.
    pub message: String,
}

/// Propose a validated budget action from a plain-English instruction without
/// mutating any database row (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on empty/oversized input; HTTP
/// 429 on Gemini rate limit; HTTP 503 when AI state is unconfigured; HTTP 500
/// on persistence or decode failures.
#[allow(clippy::unused_async)]
#[server]
pub async fn propose_budget_action(
    instruction: String,
) -> Result<AssistantProposalDto, dioxus::prelude::ServerFnError> {
    use crate::server_state::{MonthViewState, PortfolioState, TriageState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let trimmed = validate_assistant_instruction(&instruction)?;

    let month_view = MonthViewState::extract().await?;
    let triage = TriageState::extract().await?;
    let portfolio = PortfolioState::extract().await.map_err(|_| {
        dioxus::prelude::ServerFnError::ServerError {
            message:
                "Budget Assistant is not configured on this server (check AI_MODE and GEMINI_API_KEY)"
                    .to_owned(),
            code: 503,
            details: None,
        }
    })?;

    let today = home_today();
    let ctx = load_assistant_context(user.id(), today, &month_view, &triage).await?;
    let scrubbed_instruction = budget_app_services::strip_sensitive_account_info(trimmed);
    let (proposal, model_used) =
        run_assistant_proposer(&portfolio.advisor_mode, &scrubbed_instruction, &ctx).await?;

    Ok(proposal_to_dto(proposal, &ctx, model_used))
}

/// Execute a previously proposed budget action after re-validating every ID,
/// amount, and ownership check against the authenticated user
/// (`BUDGET-AUTH-GATE-1`, `SERVICE-TX-1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on invalid IDs, amounts, or
/// unowned targets; HTTP 503 when state is unconfigured; HTTP 500 on
/// persistence errors.
#[allow(clippy::unused_async)]
#[server]
pub async fn confirm_budget_action(
    action: BudgetActionDto,
) -> Result<AssistantConfirmResultDto, dioxus::prelude::ServerFnError> {
    use crate::server_state::{MonthViewState, PortfolioState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let month_view = MonthViewState::extract().await?;
    let portfolio = PortfolioState::extract().await.map_err(|_| {
        dioxus::prelude::ServerFnError::ServerError {
            message: "server unit-of-work state unavailable".to_owned(),
            code: 503,
            details: None,
        }
    })?;

    let message = execute_confirmed_action(
        user.id(),
        user.user().tracking_start_date,
        action,
        &month_view,
        &portfolio,
    )
    .await?;
    Ok(AssistantConfirmResultDto { message })
}

// ---------------------------------------------------------------------------
// Server-only helpers
// ---------------------------------------------------------------------------

#[cfg(feature = "server")]
pub(crate) async fn load_assistant_context(
    user_id: budget_domain::ids::UserId,
    today: chrono::NaiveDate,
    month_view: &crate::server_state::MonthViewState,
    triage: &crate::server_state::TriageState,
) -> Result<budget_infrastructure::AssistantContext, dioxus::prelude::ServerFnError> {
    use std::collections::HashMap;

    use budget_domain::FundKind;
    use budget_domain::enums::CategoryGrp;
    use budget_infrastructure::{AssistantContext, TriagePromptCategory, TriagePromptFund};
    use chrono::Datelike;

    let (funds, current_budget, current_month) = tokio::try_join!(
        async {
            triage
                .triage
                .list_funds(user_id)
                .await
                .map_err(|e| internal_error(&e.to_string()))
        },
        async {
            let active = month_view
                .budgets
                .find_active_for_date(user_id, today)
                .await
                .map_err(|e| internal_error(&e.to_string()))?;
            if active.is_some() {
                Ok(active)
            } else {
                month_view
                    .budgets
                    .find_current(user_id)
                    .await
                    .map_err(|e| internal_error(&e.to_string()))
            }
        },
        async {
            month_view
                .months
                .find_by_year_month(
                    user_id,
                    today.year(),
                    i32::try_from(today.month()).unwrap_or(1),
                )
                .await
                .map_err(|e| internal_error(&e.to_string()))
        },
    )?;

    let all_categories = match current_budget {
        Some(b) => month_view
            .budgets
            .list_categories(b.id)
            .await
            .map_err(|e| internal_error(&e.to_string()))?,
        None => Vec::new(),
    };
    let cat_names: HashMap<budget_domain::ids::CategoryId, String> = all_categories
        .iter()
        .map(|c| (c.id, c.name.clone()))
        .collect();
    let categories: Vec<budget_domain::Category> = all_categories
        .into_iter()
        .filter(|c| c.is_active_on(today))
        .collect();

    let (open_placeholders, recent_settled) = if let Some(m) = current_month {
        let txns = month_view
            .transactions
            .list_for_month(m.id)
            .await
            .map_err(|e| internal_error(&e.to_string()))?;
        partition_month_txns(&txns, &cat_names)
    } else {
        (Vec::new(), Vec::new())
    };

    let learned_examples = crate::services::triage::collect_learned_merchant_examples(
        user_id,
        &categories,
        month_view,
    )
    .await;

    Ok(AssistantContext {
        today,
        categories: categories
            .into_iter()
            .map(|c| TriagePromptCategory {
                id: c.id.to_string(),
                name: c.name,
                is_fixed: matches!(c.grp, CategoryGrp::Fixed),
                is_rollover: c.is_rollover_bucket,
                monthly_budget: c.amount,
            })
            .collect(),
        funds: funds
            .into_iter()
            .map(|f| TriagePromptFund {
                id: f.id.to_string(),
                name: f.name,
                is_buffer: matches!(f.kind, FundKind::Buffer),
                balance: f.balance,
            })
            .collect(),
        open_placeholders,
        recent_settled,
        learned_examples,
    })
}

#[cfg(feature = "server")]
fn partition_month_txns(
    txns: &[budget_domain::transaction::Transaction],
    cat_names: &std::collections::HashMap<budget_domain::ids::CategoryId, String>,
) -> (
    Vec<budget_infrastructure::AssistantTxnRef>,
    Vec<budget_infrastructure::AssistantTxnRef>,
) {
    use std::collections::HashSet;

    use budget_domain::enums::TransactionStatus;
    use budget_infrastructure::AssistantTxnRef;

    let already_matched: HashSet<budget_domain::ids::TransactionId> = txns
        .iter()
        .filter_map(|t| t.matched_transaction_id)
        .collect();

    let to_ref = |t: &budget_domain::transaction::Transaction| AssistantTxnRef {
        id: t.id.to_string(),
        date: t.date.to_string(),
        amount: t.amount,
        description: budget_app_services::strip_sensitive_account_info(&t.description),
        category_name: t.category_id.and_then(|id| cat_names.get(&id).cloned()),
    };

    let placeholders = txns
        .iter()
        .filter(|t| matches!(t.status, TransactionStatus::Expected) && !t.is_matched_placeholder())
        .map(to_ref)
        .collect();

    let settled = txns
        .iter()
        .filter(|t| {
            matches!(t.status, TransactionStatus::Settled)
                && !t.is_carryover()
                && !t.is_transfer
                && !t.is_income()
                && !t.is_fund_draw
                && !already_matched.contains(&t.id)
        })
        .rev()
        .take(25)
        .map(to_ref)
        .collect();

    (placeholders, settled)
}

#[cfg(feature = "server")]
pub(crate) async fn run_assistant_proposer(
    advisor_mode: &crate::server_state::PortfolioAdvisorMode,
    instruction: &str,
    ctx: &budget_infrastructure::AssistantContext,
) -> Result<(budget_infrastructure::AssistantProposal, String), dioxus::prelude::ServerFnError> {
    use std::sync::Arc;

    use budget_infrastructure::{GeminiBudgetAssistant, propose_budget_action_heuristic};

    use crate::server_state::PortfolioAdvisorMode;
    use crate::services::portfolio_review::allowed_model_ids;
    use crate::services::triage::resolve_triage_model_candidates;

    match advisor_mode {
        PortfolioAdvisorMode::Mock => Ok((
            propose_budget_action_heuristic(instruction, ctx),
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
                let assistant = GeminiBudgetAssistant::new(Arc::clone(vault), model_id.clone());
                match assistant.propose(instruction, ctx).await {
                    Ok(proposal) => return Ok((proposal, model_id)),
                    Err(
                        e @ (budget_domain::portfolio::AdvisorError::Unavailable(_)
                        | budget_domain::portfolio::AdvisorError::RateLimited(_)),
                    ) => {
                        tracing::warn!(model = %model_id, error = %e, "gemini assistant model unavailable; trying next fallback");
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

#[cfg(feature = "server")]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
fn proposal_to_dto(
    proposal: budget_infrastructure::AssistantProposal,
    ctx: &budget_infrastructure::AssistantContext,
    model_used: String,
) -> AssistantProposalDto {
    use budget_infrastructure::AssistantAction;

    let action = match proposal.action {
        AssistantAction::CreateExpectedPlaceholder {
            date,
            amount,
            description,
            category_id,
            comment,
        } => {
            let category_name = ctx
                .categories
                .iter()
                .find(|c| c.id == category_id)
                .map_or_else(|| "Category".to_owned(), |c| c.name.clone());
            BudgetActionDto::CreateExpectedPlaceholder {
                date: date.to_string(),
                amount,
                description,
                category_id,
                category_name,
                comment,
            }
        }
        AssistantAction::CreateExpectedPlaceholders { items } => {
            let dto_items = items
                .into_iter()
                .map(|item| {
                    let category_name = ctx
                        .categories
                        .iter()
                        .find(|c| c.id == item.category_id)
                        .map_or_else(|| "Category".to_owned(), |c| c.name.clone());
                    PendingPlaceholderItemDto {
                        date: item.date.to_string(),
                        amount: item.amount,
                        description: item.description,
                        category_id: item.category_id,
                        category_name,
                        comment: item.comment,
                    }
                })
                .collect();
            BudgetActionDto::CreateExpectedPlaceholders { items: dto_items }
        }
        AssistantAction::RecordLargePurchaseSpread {
            date,
            amount,
            description,
            fund_id,
            months,
        } => {
            let fund_name = ctx
                .funds
                .iter()
                .find(|f| f.id == fund_id)
                .map_or_else(|| "Buffer".to_owned(), |f| f.name.clone());
            BudgetActionDto::RecordLargePurchaseSpread {
                date: date.to_string(),
                amount,
                description,
                fund_id,
                fund_name,
                months,
            }
        }
        AssistantAction::ContributeToFund {
            date,
            amount,
            fund_id,
        } => {
            let fund_name = ctx
                .funds
                .iter()
                .find(|f| f.id == fund_id)
                .map_or_else(|| "Fund".to_owned(), |f| f.name.clone());
            BudgetActionDto::ContributeToFund {
                date: date.to_string(),
                amount,
                fund_id,
                fund_name,
            }
        }
        AssistantAction::CreateSavingsFund { name } => BudgetActionDto::CreateSavingsFund { name },
        AssistantAction::MatchPlaceholder {
            placeholder_id,
            real_transaction_id,
        } => {
            let placeholder_desc = ctx
                .open_placeholders
                .iter()
                .find(|p| p.id == placeholder_id)
                .map_or_else(|| placeholder_id.clone(), |p| p.description.clone());
            let real_desc = ctx
                .recent_settled
                .iter()
                .find(|r| r.id == real_transaction_id)
                .map_or_else(|| real_transaction_id.clone(), |r| r.description.clone());
            BudgetActionDto::MatchPlaceholder {
                placeholder_id,
                placeholder_desc,
                real_transaction_id,
                real_desc,
            }
        }
        AssistantAction::CreateSettledTransaction {
            date,
            amount,
            description,
            category_id,
            comment,
        } => {
            let category_name = ctx
                .categories
                .iter()
                .find(|c| c.id == category_id)
                .map_or_else(|| "Other".to_owned(), |c| c.name.clone());
            BudgetActionDto::CreateSettledTransaction {
                date: date.to_string(),
                amount,
                description,
                category_id,
                category_name,
                comment,
            }
        }
        AssistantAction::DeleteTransaction {
            transaction_id,
            description,
            amount,
        } => BudgetActionDto::DeleteTransaction {
            transaction_id,
            description,
            amount,
        },
        AssistantAction::AnswerQuestion { answer } => BudgetActionDto::AnswerQuestion { answer },
        AssistantAction::Clarify { question } => BudgetActionDto::Clarify { question },
    };

    AssistantProposalDto {
        summary: proposal.summary,
        action,
        model_used,
    }
}

#[cfg(feature = "server")]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
async fn execute_confirmed_action(
    user_id: budget_domain::ids::UserId,
    tracking_start_date: chrono::NaiveDate,
    action: BudgetActionDto,
    month_view: &crate::server_state::MonthViewState,
    portfolio: &crate::server_state::PortfolioState,
) -> Result<String, dioxus::prelude::ServerFnError> {
    let now = chrono::Utc::now();
    match action {
        BudgetActionDto::AnswerQuestion { .. } | BudgetActionDto::Clarify { .. } => Err(
            bad_request("read-only assistant responses cannot be executed"),
        ),
        BudgetActionDto::CreateSettledTransaction {
            date,
            amount,
            description,
            category_id,
            comment,
            ..
        } => {
            exec_create_settled_transaction(
                user_id,
                tracking_start_date,
                &date,
                amount,
                &description,
                &category_id,
                comment,
                now,
                month_view,
            )
            .await
        }
        BudgetActionDto::DeleteTransaction { transaction_id, .. } => {
            exec_delete_transaction(user_id, &transaction_id, month_view).await
        }
        BudgetActionDto::CreateExpectedPlaceholder {
            date,
            amount,
            description,
            category_id,
            comment,
            ..
        } => {
            exec_create_placeholder(
                user_id,
                tracking_start_date,
                &date,
                amount,
                &description,
                &category_id,
                comment,
                now,
                month_view,
            )
            .await
        }
        BudgetActionDto::CreateExpectedPlaceholders { items } => {
            exec_create_placeholders(user_id, tracking_start_date, items, now, month_view).await
        }
        BudgetActionDto::RecordLargePurchaseSpread {
            date,
            amount,
            description,
            fund_id,
            months,
            ..
        } => {
            exec_spread_purchase(
                user_id,
                tracking_start_date,
                &date,
                amount,
                &description,
                &fund_id,
                months,
                now,
                month_view,
                portfolio,
            )
            .await
        }
        BudgetActionDto::ContributeToFund {
            date,
            amount,
            fund_id,
            ..
        } => {
            exec_contribute(
                user_id,
                tracking_start_date,
                &date,
                amount,
                &fund_id,
                now,
                month_view,
                portfolio,
            )
            .await
        }
        BudgetActionDto::CreateSavingsFund { name } => {
            exec_create_fund(user_id, &name, now, month_view).await
        }
        BudgetActionDto::MatchPlaceholder {
            placeholder_id,
            real_transaction_id,
            ..
        } => {
            exec_match_placeholder(
                user_id,
                &placeholder_id,
                &real_transaction_id,
                now,
                month_view,
                portfolio,
            )
            .await
        }
    }
}

#[cfg(feature = "server")]
#[allow(clippy::too_many_arguments)]
async fn exec_create_placeholder(
    user_id: budget_domain::ids::UserId,
    tracking_start_date: chrono::NaiveDate,
    date: &str,
    amount: Money,
    description: &str,
    category_id: &str,
    comment: Option<String>,
    now: chrono::DateTime<chrono::Utc>,
    month_view: &crate::server_state::MonthViewState,
) -> Result<String, dioxus::prelude::ServerFnError> {
    use budget_domain::enums::{TransactionSource, TransactionStatus};
    use budget_domain::ids::{CategoryId, TransactionId};
    use budget_domain::transaction::Transaction;

    let amount = validate_positive_cents(amount, "placeholder amount")?;
    let parsed_date = parse_iso_date(date)?;
    let cat_id = CategoryId::new(parse_uuid(category_id, "category_id")?);
    let month =
        resolve_open_month_for_write(user_id, parsed_date, tracking_start_date, month_view).await?;

    let cats = month_view
        .budgets
        .list_categories(month.budget_id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;
    let Some(cat) = cats.into_iter().find(|c| c.id == cat_id) else {
        return Err(bad_request(
            "category does not belong to your active budget",
        ));
    };

    let desc = budget_app_services::strip_sensitive_account_info(description.trim());
    if desc.is_empty() {
        return Err(bad_request("placeholder description cannot be empty"));
    }
    let clean_comment = comment
        .map(|c| {
            budget_app_services::strip_sensitive_account_info(c.trim())
                .chars()
                .take(200)
                .collect::<String>()
        })
        .filter(|c| !c.is_empty());

    let txn = Transaction {
        id: TransactionId::generate(),
        user_id,
        month_id: month.id,
        category_id: Some(cat.id),
        account_id: None,
        date: parsed_date,
        amount: -amount,
        description: desc.clone(),
        source: TransactionSource::Manual,
        plaid_transaction_id: None,
        status: TransactionStatus::Expected,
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
    };
    month_view
        .transactions
        .save(&txn, None)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    let eff_date = budget_domain::effective_pending_month_date(parsed_date);
    if eff_date == parsed_date {
        Ok(format!(
            "Added pending expense '{desc}' (-${}) in {} on {parsed_date}.",
            amount.as_decimal(),
            cat.name
        ))
    } else {
        use chrono::Datelike;
        Ok(format!(
            "Added pending expense '{desc}' (-${}) in {} dated {parsed_date} — carried into {:04}-{:02} Pending because {parsed_date} is on/after the last business day of the month.",
            amount.as_decimal(),
            cat.name,
            eff_date.year(),
            eff_date.month()
        ))
    }
}

/// Consume one pre-existing open-placeholder slot if present.
///
/// Only counts populated from already-persisted DB `expected` rows are decremented
/// (never incremented for items newly created in the same batch), so two genuinely
/// distinct same-amount/same-merchant charges in one paste are BOTH preserved while
/// re-pasting the same bank table later skips already-open rows.
#[cfg(feature = "server")]
pub(crate) fn consume_existing_pending_dup(
    existing_counts: &mut std::collections::HashMap<
        (budget_domain::ids::MonthId, Money, String),
        usize,
    >,
    key: &(budget_domain::ids::MonthId, Money, String),
) -> bool {
    if let Some(count) = existing_counts.get_mut(key)
        && *count > 0
    {
        *count -= 1;
        return true;
    }
    false
}

#[cfg(feature = "server")]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
async fn exec_create_placeholders(
    user_id: budget_domain::ids::UserId,
    tracking_start_date: chrono::NaiveDate,
    items: Vec<PendingPlaceholderItemDto>,
    now: chrono::DateTime<chrono::Utc>,
    month_view: &crate::server_state::MonthViewState,
) -> Result<String, dioxus::prelude::ServerFnError> {
    use std::collections::{HashMap, HashSet};

    use budget_domain::enums::{TransactionSource, TransactionStatus};
    use budget_domain::ids::{BudgetId, CategoryId, MonthId, TransactionId};
    use budget_domain::transaction::Transaction;
    use budget_infrastructure::normalize_merchant_key;

    if items.is_empty() {
        return Err(bad_request("no pending transactions to add"));
    }
    if items.len() > 50 {
        return Err(bad_request("at most 50 pending transactions per batch"));
    }

    // Phase 1: pre-validate every item and cache per-month open placeholders &
    // per-budget categories BEFORE writing any row (no N+1, no partial batch writes).
    let mut existing_counts: HashMap<(MonthId, Money, String), usize> = HashMap::new();
    let mut loaded_months: HashSet<MonthId> = HashSet::new();
    let mut budget_categories: HashMap<BudgetId, HashSet<CategoryId>> = HashMap::new();
    let mut to_save: Vec<Transaction> = Vec::with_capacity(items.len());
    let mut skipped_dups: usize = 0;
    let mut deferred_next_month: usize = 0;

    for item in items {
        let amount = validate_positive_cents(item.amount, "placeholder amount")?;
        let parsed_date = parse_iso_date(&item.date)?;
        let cat_id = CategoryId::new(parse_uuid(&item.category_id, "category_id")?);
        let month =
            resolve_open_month_for_write(user_id, parsed_date, tracking_start_date, month_view)
                .await?;

        if loaded_months.insert(month.id) {
            let existing = month_view
                .transactions
                .list_for_month(month.id)
                .await
                .map_err(|e| internal_error(&e.to_string()))?;
            for t in existing {
                if t.status == TransactionStatus::Expected && !t.is_matched_placeholder() {
                    let key = (month.id, t.amount, normalize_merchant_key(&t.description));
                    *existing_counts.entry(key).or_insert(0) += 1;
                }
            }
        }

        if let std::collections::hash_map::Entry::Vacant(entry) =
            budget_categories.entry(month.budget_id)
        {
            let cats = month_view
                .budgets
                .list_categories(month.budget_id)
                .await
                .map_err(|e| internal_error(&e.to_string()))?;
            entry.insert(cats.into_iter().map(|c| c.id).collect());
        }
        let valid_cat = budget_categories
            .get(&month.budget_id)
            .is_some_and(|set| set.contains(&cat_id));
        if !valid_cat {
            return Err(bad_request(
                "category does not belong to your active budget",
            ));
        }

        let desc = budget_app_services::strip_sensitive_account_info(item.description.trim());
        if desc.is_empty() {
            continue;
        }
        let dedup_key = (month.id, -amount, normalize_merchant_key(&desc));
        if consume_existing_pending_dup(&mut existing_counts, &dedup_key) {
            skipped_dups += 1;
            continue;
        }

        let clean_comment = item
            .comment
            .map(|c| {
                budget_app_services::strip_sensitive_account_info(c.trim())
                    .chars()
                    .take(200)
                    .collect::<String>()
            })
            .filter(|c| !c.is_empty());

        if budget_domain::effective_pending_month_date(parsed_date) != parsed_date {
            deferred_next_month += 1;
        }
        to_save.push(Transaction {
            id: TransactionId::generate(),
            user_id,
            month_id: month.id,
            category_id: Some(cat_id),
            account_id: None,
            date: parsed_date,
            amount: -amount,
            description: desc,
            source: TransactionSource::Manual,
            plaid_transaction_id: None,
            status: TransactionStatus::Expected,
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

    // Phase 2: persist the fully-validated batch.
    let added = to_save.len();
    for txn in &to_save {
        month_view
            .transactions
            .save(txn, None)
            .await
            .map_err(|e| internal_error(&e.to_string()))?;
    }

    let mut msg = format!("Added {added} pending transaction(s)");
    if skipped_dups > 0 {
        let _ = write!(msg, " ({skipped_dups} already pending skipped)");
    }
    if deferred_next_month > 0 {
        let _ = write!(
            msg,
            "; {deferred_next_month} carried into next month's Pending (last business day rule)"
        );
    }
    msg.push('.');
    Ok(msg)
}

#[cfg(feature = "server")]
#[allow(clippy::too_many_arguments)]
async fn exec_create_settled_transaction(
    user_id: budget_domain::ids::UserId,
    tracking_start_date: chrono::NaiveDate,
    date: &str,
    amount: Money,
    description: &str,
    category_id: &str,
    comment: Option<String>,
    now: chrono::DateTime<chrono::Utc>,
    month_view: &crate::server_state::MonthViewState,
) -> Result<String, dioxus::prelude::ServerFnError> {
    use budget_domain::enums::{TransactionSource, TransactionStatus};
    use budget_domain::ids::{CategoryId, TransactionId};
    use budget_domain::transaction::Transaction;

    let amount = validate_positive_cents(amount, "expense amount")?;
    let parsed_date = parse_iso_date(date)?;
    let cat_id = CategoryId::new(parse_uuid(category_id, "category_id")?);
    let month =
        resolve_open_month_for_write(user_id, parsed_date, tracking_start_date, month_view).await?;

    let cats = month_view
        .budgets
        .list_categories(month.budget_id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;
    let Some(cat) = cats.into_iter().find(|c| c.id == cat_id) else {
        return Err(bad_request(
            "category does not belong to your active budget",
        ));
    };

    let desc = budget_app_services::strip_sensitive_account_info(description.trim());
    if desc.is_empty() {
        return Err(bad_request("expense description cannot be empty"));
    }
    let clean_comment = comment
        .map(|c| {
            budget_app_services::strip_sensitive_account_info(c.trim())
                .chars()
                .take(200)
                .collect::<String>()
        })
        .filter(|c| !c.is_empty());

    let txn = Transaction {
        id: TransactionId::generate(),
        user_id,
        month_id: month.id,
        category_id: Some(cat.id),
        account_id: None,
        date: parsed_date,
        amount: -amount,
        description: desc.clone(),
        source: TransactionSource::Manual,
        plaid_transaction_id: None,
        status: TransactionStatus::Settled,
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
    };
    month_view
        .transactions
        .save(&txn, None)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    Ok(format!(
        "Recorded settled expense '{desc}' (-${}) in {} on {parsed_date}.",
        amount.as_decimal(),
        cat.name
    ))
}

#[cfg(feature = "server")]
async fn exec_delete_transaction(
    user_id: budget_domain::ids::UserId,
    transaction_id: &str,
    month_view: &crate::server_state::MonthViewState,
) -> Result<String, dioxus::prelude::ServerFnError> {
    use budget_domain::enums::MonthStatus;
    use budget_domain::ids::TransactionId;

    let txn_id = TransactionId::new(parse_uuid(transaction_id, "transaction_id")?);
    let Some(txn) = month_view
        .transactions
        .find_by_id(txn_id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?
    else {
        return Err(bad_request("transaction not found"));
    };
    if txn.user_id != user_id {
        return Err(bad_request("transaction not found"));
    }
    if txn.is_carryover() {
        return Err(bad_request(
            "system rollover transactions cannot be deleted (BUDGET-ROLLOVER-INTEGRITY-1)",
        ));
    }
    let Some(month) = month_view
        .months
        .find_by_id(txn.month_id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?
    else {
        return Err(bad_request("month not found"));
    };
    if month.status != MonthStatus::Open {
        return Err(bad_request(
            "cannot delete a transaction from a closed month",
        ));
    }

    month_view
        .transactions
        .delete(txn.id, None)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    Ok(format!(
        "Deleted '{}' ({}) on {}.",
        txn.description,
        txn.amount.as_decimal(),
        txn.date
    ))
}

#[cfg(feature = "server")]
#[allow(clippy::too_many_arguments)]
async fn exec_spread_purchase(
    user_id: budget_domain::ids::UserId,
    tracking_start_date: chrono::NaiveDate,
    date: &str,
    amount: Money,
    description: &str,
    fund_id: &str,
    months: i32,
    now: chrono::DateTime<chrono::Utc>,
    month_view: &crate::server_state::MonthViewState,
    portfolio: &crate::server_state::PortfolioState,
) -> Result<String, dioxus::prelude::ServerFnError> {
    use std::sync::Arc;

    use budget_app_services::{FundService, LargePurchaseResolution};
    use budget_domain::enums::FundKind;
    use budget_domain::ids::FundId;

    let amount = validate_positive_cents(amount, "purchase amount")?;
    if !(2..=24).contains(&months) {
        return Err(bad_request("months must be between 2 and 24"));
    }
    let parsed_date = parse_iso_date(date)?;
    let fund_id = FundId::new(parse_uuid(fund_id, "fund_id")?);
    let fund = require_owned_fund(user_id, fund_id, month_view).await?;
    if fund.kind != FundKind::Buffer {
        return Err(bad_request("spreading a purchase requires a buffer fund"));
    }
    let month =
        resolve_open_month_for_write(user_id, parsed_date, tracking_start_date, month_view).await?;
    let rollover = month_view
        .budgets
        .find_rollover_bucket(month.budget_id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?
        .ok_or_else(|| internal_error("budget has no rollover bucket"))?;

    let desc = budget_app_services::strip_sensitive_account_info(description.trim());
    if desc.is_empty() {
        return Err(bad_request("purchase description cannot be empty"));
    }

    let fund_svc = FundService::new(
        Arc::clone(&month_view.funds),
        Arc::clone(&month_view.transactions),
        Arc::clone(&month_view.budgets),
        Arc::clone(&portfolio.uow),
    );
    fund_svc
        .record_large_purchase(
            user_id,
            month.id,
            rollover.id,
            amount,
            desc.clone(),
            parsed_date,
            LargePurchaseResolution::BufferFinanced { fund_id, months },
            now,
        )
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    Ok(format!(
        "Recorded '{desc}' (${}) financed from '{}' over {months} monthly installments.",
        amount.as_decimal(),
        fund.name
    ))
}

#[cfg(feature = "server")]
#[allow(clippy::too_many_arguments)]
async fn exec_contribute(
    user_id: budget_domain::ids::UserId,
    tracking_start_date: chrono::NaiveDate,
    date: &str,
    amount: Money,
    fund_id: &str,
    now: chrono::DateTime<chrono::Utc>,
    month_view: &crate::server_state::MonthViewState,
    portfolio: &crate::server_state::PortfolioState,
) -> Result<String, dioxus::prelude::ServerFnError> {
    use std::sync::Arc;

    use budget_app_services::FundService;
    use budget_domain::enums::FundKind;
    use budget_domain::ids::FundId;

    let amount = validate_positive_cents(amount, "contribution amount")?;
    let parsed_date = parse_iso_date(date)?;
    let fund_id = FundId::new(parse_uuid(fund_id, "fund_id")?);
    let fund = require_owned_fund(user_id, fund_id, month_view).await?;
    let month =
        resolve_open_month_for_write(user_id, parsed_date, tracking_start_date, month_view).await?;
    let rollover = month_view
        .budgets
        .find_rollover_bucket(month.budget_id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?
        .ok_or_else(|| internal_error("budget has no rollover bucket"))?;

    let fund_svc = FundService::new(
        Arc::clone(&month_view.funds),
        Arc::clone(&month_view.transactions),
        Arc::clone(&month_view.budgets),
        Arc::clone(&portfolio.uow),
    );
    let updated = fund_svc
        .contribute(fund_id, month.id, rollover.id, amount, parsed_date, now)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    if fund.kind == FundKind::Buffer {
        Ok(format!(
            "Contributed ${} to buffer fund '{}'.",
            amount.as_decimal(),
            fund.name
        ))
    } else {
        Ok(format!(
            "Contributed ${} to '{}' (new balance: ${}).",
            amount.as_decimal(),
            fund.name,
            updated.balance.as_decimal()
        ))
    }
}

#[cfg(feature = "server")]
async fn exec_create_fund(
    user_id: budget_domain::ids::UserId,
    name: &str,
    now: chrono::DateTime<chrono::Utc>,
    month_view: &crate::server_state::MonthViewState,
) -> Result<String, dioxus::prelude::ServerFnError> {
    use budget_domain::enums::FundKind;
    use budget_domain::fund::Fund;
    use budget_domain::ids::FundId;

    let clean = budget_app_services::strip_sensitive_account_info(name.trim());
    if clean.is_empty() || clean.chars().count() > 80 {
        return Err(bad_request("fund name must be 1 to 80 characters"));
    }
    let fund = Fund {
        id: FundId::generate(),
        user_id,
        name: clean.clone(),
        kind: FundKind::Surplus,
        balance: Money::ZERO,
        target_balance: None,
        compulsory_repayment: false,
        created_at: now,
    };
    month_view
        .funds
        .save(&fund, None)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;
    Ok(format!(
        "Created new savings fund '{clean}' starting at $0.00."
    ))
}

#[cfg(feature = "server")]
async fn exec_match_placeholder(
    user_id: budget_domain::ids::UserId,
    placeholder_id: &str,
    real_transaction_id: &str,
    now: chrono::DateTime<chrono::Utc>,
    month_view: &crate::server_state::MonthViewState,
    portfolio: &crate::server_state::PortfolioState,
) -> Result<String, dioxus::prelude::ServerFnError> {
    use std::sync::Arc;

    use budget_app_services::ExpectedExpenseService;
    use budget_domain::ids::TransactionId;

    let ph_id = TransactionId::new(parse_uuid(placeholder_id, "placeholder_id")?);
    let real_id = TransactionId::new(parse_uuid(real_transaction_id, "real_transaction_id")?);

    // Independent reads run concurrently (ARCH-PARALLEL-INDEPENDENT-1).
    let (ph_opt, real_opt) = tokio::try_join!(
        async {
            month_view
                .transactions
                .find_by_id(ph_id)
                .await
                .map_err(|e| internal_error(&e.to_string()))
        },
        async {
            month_view
                .transactions
                .find_by_id(real_id)
                .await
                .map_err(|e| internal_error(&e.to_string()))
        },
    )?;

    let ph = ph_opt.ok_or_else(|| bad_request("placeholder transaction not found"))?;
    let real = real_opt.ok_or_else(|| bad_request("settled transaction not found"))?;
    validate_match_pair(user_id, &ph, &real)?;

    let svc = ExpectedExpenseService::new(
        Arc::clone(&month_view.transactions),
        Arc::clone(&portfolio.uow),
    );
    svc.match_expected(ph_id, real_id, now)
        .await
        .map_err(|e| bad_request(&e.to_string()))?;

    Ok(format!(
        "Matched placeholder '{}' to settled transaction '{}'.",
        ph.description, real.description
    ))
}

#[cfg(feature = "server")]
async fn require_owned_fund(
    user_id: budget_domain::ids::UserId,
    fund_id: budget_domain::ids::FundId,
    month_view: &crate::server_state::MonthViewState,
) -> Result<budget_domain::fund::Fund, dioxus::prelude::ServerFnError> {
    month_view
        .funds
        .list_for_user(user_id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?
        .into_iter()
        .find(|f| f.id == fund_id)
        .ok_or_else(|| bad_request("fund is not one of your funds"))
}

/// Resolve an OPEN month for `date` without ever calling `ensure_current_month`
/// on a future date (which would prematurely lock intermediate rollovers —
/// `BUDGET-ROLLOVER-INTEGRITY-1`, `BUDGET-CUTOVER-1`).
#[cfg(feature = "server")]
pub(crate) async fn resolve_open_month_for_write(
    user_id: budget_domain::ids::UserId,
    date: chrono::NaiveDate,
    tracking_start_date: chrono::NaiveDate,
    month_view: &crate::server_state::MonthViewState,
) -> Result<budget_domain::month::Month, dioxus::prelude::ServerFnError> {
    use chrono::Datelike;

    let today = home_today();
    let is_current_month = validate_write_date(date, tracking_start_date, today)?;

    let year = date.year();
    let month_num = i32::try_from(date.month()).unwrap_or(1);
    if let Some(existing) = month_view
        .months
        .find_by_year_month(user_id, year, month_num)
        .await
        .map_err(|e| internal_error(&e.to_string()))?
    {
        return ensure_month_open(existing);
    }

    if is_current_month {
        month_view
            .lifecycle
            .ensure_current_month(user_id, chrono::Utc::now())
            .await
            .map_err(|e| internal_error(&e.to_string()))?;
        if let Some(created) = month_view
            .months
            .find_by_year_month(user_id, year, month_num)
            .await
            .map_err(|e| internal_error(&e.to_string()))?
        {
            return ensure_month_open(created);
        }
    }

    Err(bad_request(&format!(
        "month {year:04}-{month_num:02} does not exist yet — record entries in an open month"
    )))
}

/// Validate a write date against `tracking_start_date` (`BUDGET-CUTOVER-1`) and
/// `today`, returning `Ok(true)` iff `(date.year, date.month) == (today.year, today.month)`.
#[cfg(feature = "server")]
fn validate_write_date(
    date: chrono::NaiveDate,
    tracking_start_date: chrono::NaiveDate,
    today: chrono::NaiveDate,
) -> Result<bool, dioxus::prelude::ServerFnError> {
    use chrono::Datelike;

    if date < tracking_start_date {
        return Err(bad_request(&format!(
            "date {date} is before your tracking start date ({tracking_start_date})"
        )));
    }
    let target_ym = (date.year(), date.month());
    let today_ym = (today.year(), today.month());
    if target_ym > today_ym {
        return Err(bad_request(&format!(
            "month {:04}-{:02} is in the future and not open yet — record entries in the current open month",
            date.year(),
            date.month()
        )));
    }
    Ok(target_ym == today_ym)
}

#[cfg(feature = "server")]
fn ensure_month_open(
    month: budget_domain::month::Month,
) -> Result<budget_domain::month::Month, dioxus::prelude::ServerFnError> {
    use budget_domain::enums::MonthStatus;

    if month.status != MonthStatus::Open {
        return Err(bad_request(&format!(
            "month {:04}-{:02} is already closed and cannot be modified",
            month.year, month.month
        )));
    }
    Ok(month)
}

/// Reject non-positive or sub-cent wire `Money` (`BUDGET-MONEY-1`).
#[cfg(feature = "server")]
fn validate_positive_cents(
    amount: Money,
    field: &str,
) -> Result<Money, dioxus::prelude::ServerFnError> {
    let rounded = amount.round_to_cents();
    if rounded != amount {
        return Err(bad_request(&format!(
            "{field} must have at most 2 decimal places"
        )));
    }
    if !rounded.is_positive() {
        return Err(bad_request(&format!("{field} must be positive")));
    }
    Ok(rounded)
}

/// Defense-in-depth checks for matching an expected placeholder to a settled
/// expense (`BUDGET-AUTH-GATE-1`, `BUDGET-SETTLE-ON-MATCH-1`).
#[cfg(feature = "server")]
fn validate_match_pair(
    user_id: budget_domain::ids::UserId,
    placeholder: &budget_domain::transaction::Transaction,
    real: &budget_domain::transaction::Transaction,
) -> Result<(), dioxus::prelude::ServerFnError> {
    if placeholder.user_id != user_id || real.user_id != user_id {
        return Err(bad_request("transactions must belong to your account"));
    }
    if real.is_transfer || real.is_carryover() || real.is_income() || real.is_fund_draw {
        return Err(bad_request(
            "cannot match an expense placeholder to a transfer, rollover, income, or fund-draw row",
        ));
    }
    Ok(())
}

#[cfg(feature = "server")]
fn home_today() -> chrono::NaiveDate {
    use chrono::TimeZone;
    chrono_tz::America::New_York
        .from_utc_datetime(&chrono::Utc::now().naive_utc())
        .date_naive()
}

#[cfg(feature = "server")]
fn parse_iso_date(raw: &str) -> Result<chrono::NaiveDate, dioxus::prelude::ServerFnError> {
    chrono::NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        .map_err(|_| bad_request("date must be YYYY-MM-DD"))
}

#[cfg(feature = "server")]
fn parse_uuid(raw: &str, field: &str) -> Result<uuid::Uuid, dioxus::prelude::ServerFnError> {
    uuid::Uuid::parse_str(raw).map_err(|_| bad_request(&format!("malformed {field}")))
}

#[cfg(feature = "server")]
fn bad_request(message: &str) -> dioxus::prelude::ServerFnError {
    dioxus::prelude::ServerFnError::ServerError {
        message: message.to_owned(),
        code: 400,
        details: None,
    }
}

#[cfg(feature = "server")]
fn internal_error(message: &str) -> dioxus::prelude::ServerFnError {
    dioxus::prelude::ServerFnError::ServerError {
        message: message.to_owned(),
        code: 500,
        details: None,
    }
}

/// Maximum length accepted for a budget assistant instruction or pasted order
/// confirmation email (`ARCH-BOUNDARY-VALIDATION-1`).
#[cfg(feature = "server")]
const MAX_ASSISTANT_INSTRUCTION_CHARS: usize = 8_000;

/// Validate and trim an assistant instruction at the server boundary.
#[cfg(feature = "server")]
fn validate_assistant_instruction(raw: &str) -> Result<&str, dioxus::prelude::ServerFnError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(bad_request("enter an instruction for the budget assistant"));
    }
    if trimmed.chars().count() > MAX_ASSISTANT_INSTRUCTION_CHARS {
        return Err(bad_request(
            "instruction or pasted email must be 8,000 characters or fewer",
        ));
    }
    Ok(trimmed)
}

#[cfg(all(test, feature = "server"))]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use std::str::FromStr;

    use budget_domain::enums::{IncomeKind, MonthStatus, TransactionSource, TransactionStatus};
    use budget_domain::ids::{BudgetId, MonthId, TransactionId, UserId};
    use budget_domain::month::Month;
    use budget_domain::transaction::Transaction;
    use chrono::{NaiveDate, Utc};
    use rust_decimal::Decimal;

    use super::*;

    fn money(s: &str) -> Money {
        Money::from_decimal(Decimal::from_str(s).expect("decimal"))
    }

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("date")
    }

    fn sample_txn(user_id: UserId, status: TransactionStatus) -> Transaction {
        let now = Utc::now();
        Transaction {
            id: TransactionId::generate(),
            user_id,
            month_id: MonthId::generate(),
            category_id: None,
            account_id: None,
            date: date(2026, 12, 1),
            amount: money("-100.00"),
            description: "Sample".to_owned(),
            source: TransactionSource::Manual,
            plaid_transaction_id: None,
            status,
            income_kind: None,
            is_rollover: false,
            is_fund_draw: false,
            is_carryover_correction: false,
            split_parent_id: None,
            held_label: None,
            local_name: None,
            matched_transaction_id: None,
            comment: None,
            is_transfer: false,
            plaid_category: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn validate_positive_cents_rejects_zero_negative_and_sub_cent() {
        assert!(validate_positive_cents(money("0.00"), "amount").is_err());
        assert!(validate_positive_cents(money("-10.00"), "amount").is_err());
        assert!(validate_positive_cents(money("0.001"), "amount").is_err());
        assert!(validate_positive_cents(money("12.345"), "amount").is_err());
        assert_eq!(
            validate_positive_cents(money("450.50"), "amount").expect("valid"),
            money("450.50")
        );
    }

    #[test]
    fn validate_write_date_blocks_pre_cutover_and_future_months() {
        let cutover = date(2026, 11, 1);
        let today = date(2026, 12, 1);

        assert!(validate_write_date(date(2026, 10, 31), cutover, today).is_err());
        assert!(validate_write_date(date(2027, 1, 1), cutover, today).is_err());
        assert!(validate_write_date(date(2099, 12, 15), cutover, today).is_err());

        // Same month as today (even a future day in the current open month) is allowed.
        assert!(validate_write_date(date(2026, 12, 15), cutover, today).expect("current month"));
        // Existing prior month within cutover returns is_current_month = false.
        assert!(!validate_write_date(date(2026, 11, 20), cutover, today).expect("prior month"));
    }

    #[test]
    fn ensure_month_open_rejects_closed_months() {
        let open_m = Month {
            id: MonthId::generate(),
            user_id: UserId::generate(),
            budget_id: BudgetId::generate(),
            year: 2026,
            month: 12,
            status: MonthStatus::Open,
            opened_at: Utc::now(),
            closed_at: None,
        };
        assert!(ensure_month_open(open_m.clone()).is_ok());

        let closed_m = Month {
            status: MonthStatus::Closed,
            ..open_m
        };
        assert!(ensure_month_open(closed_m).is_err());
    }

    #[test]
    fn validate_match_pair_enforces_ownership_and_excludes_non_expenses() {
        let owner = UserId::generate();
        let other = UserId::generate();
        let ph = sample_txn(owner, TransactionStatus::Expected);
        let settled = sample_txn(owner, TransactionStatus::Settled);
        assert!(validate_match_pair(owner, &ph, &settled).is_ok());

        let foreign = sample_txn(other, TransactionStatus::Settled);
        assert!(validate_match_pair(owner, &ph, &foreign).is_err());

        let mut transfer = settled.clone();
        transfer.is_transfer = true;
        assert!(validate_match_pair(owner, &ph, &transfer).is_err());

        let mut income = settled.clone();
        income.income_kind = Some(IncomeKind::New);
        assert!(validate_match_pair(owner, &ph, &income).is_err());

        let mut draw = settled;
        draw.is_fund_draw = true;
        assert!(validate_match_pair(owner, &ph, &draw).is_err());
    }

    #[test]
    fn validate_assistant_instruction_allows_pasted_emails_up_to_8000_chars() {
        assert!(validate_assistant_instruction("   ").is_err());
        let at_limit = "a".repeat(MAX_ASSISTANT_INSTRUCTION_CHARS);
        assert_eq!(
            validate_assistant_instruction(&at_limit).expect("at limit"),
            at_limit.as_str()
        );
        let over_limit = "a".repeat(MAX_ASSISTANT_INSTRUCTION_CHARS + 1);
        assert!(validate_assistant_instruction(&over_limit).is_err());
    }

    #[test]
    fn consume_existing_pending_dup_preserves_same_batch_duplicate_amounts() {
        use std::collections::HashMap;

        let month_id = MonthId::generate();
        let key = (
            month_id,
            Money::from_minor(-1_500),
            "amazon marketplace".to_owned(),
        );

        // Fresh paste of two distinct $15.00 Amazon orders when DB has 0 open rows:
        // BOTH must pass through (neither is dropped).
        let mut counts = HashMap::new();
        assert!(!consume_existing_pending_dup(&mut counts, &key));
        assert!(!consume_existing_pending_dup(&mut counts, &key));

        // Next day: DB already has 1 open $15.00 Amazon row, user pastes 2:
        // first matches existing (skipped), second is kept!
        counts.insert(key.clone(), 1);
        assert!(consume_existing_pending_dup(&mut counts, &key));
        assert!(!consume_existing_pending_dup(&mut counts, &key));
    }
}
