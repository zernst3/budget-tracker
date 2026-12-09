//! Budget, category lifecycle, and income settings server functions
//! (`BUDGET-AUTH-GATE-1`, `BUDGET-MONEY-1`, `BUDGET-ROLLOVER-INTEGRITY-1`,
//! `SPEC §4.1`, `§4.2`, `§4.8`).
//!
//! Lets the authenticated user:
//!   - read and update their **Expected Monthly Income** (semimonthly, 2 equal
//!     paychecks/month), immediately refreshing the live `IncomeExpectation` used
//!     by both the Ledger `Income − Expenses` summary and month rollover;
//!   - read, edit, **add**, **soft-delete (effective following month)**, and
//!     **restore** categories in any owned budget version; and
//!   - **start a new versioned budget** (e.g. a new yearly budget starting in
//!     March) that closes the previous version on the day prior, clones all
//!     active categories preserving `category_key` lineage, and leaves past
//!     months completely frozen.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use budget_domain::Money;

/// One budget version summary shown in the version selector on `/account`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetVersionSummaryDto {
    /// Stable budget version id (UUID string).
    pub id: String,
    /// Human-readable budget name (e.g. `"2026 Budget"`, `"2027 Budget"`).
    pub name: String,
    /// First date this version is in effect (ISO `YYYY-MM-DD`).
    pub effective_from: String,
    /// Inclusive end date (ISO `YYYY-MM-DD`), or `None` for the open-ended version.
    pub effective_to: Option<String>,
    /// `true` when `effective_to` is `None`.
    pub is_current: bool,
}

/// One budget category's editable settings row (WASM-clean wire DTO).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetCategorySettingDto {
    /// Stable category id (UUID string).
    pub id: String,
    /// Display name.
    pub name: String,
    /// Monthly budgeted amount (`Money`, exact cents).
    pub amount: Money,
    /// `true` when this category uses the "assumed expense" (`CategoryGrp::Fixed`)
    /// placeholder behavior intra-month.
    pub is_assumed_expense: bool,
    /// `true` for the single rolling `"Other"` bucket (cannot be toggled to
    /// assumed-expense fixed or retired).
    pub is_rollover: bool,
    /// Optional number of expected bills per month (e.g. `2` for Utilities).
    pub expected_bills: Option<i32>,
    /// Display order within the budget version.
    pub sort_order: i32,
    /// Optional inclusive soft-delete cutoff date (ISO `YYYY-MM-DD`, e.g.
    /// `"2026-12-31"`). When set, the category remains active through that
    /// month and drops out starting the following month.
    pub effective_until: Option<String>,
}

/// The user's expected monthly income configuration (WASM-clean wire DTO).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomeSettingDto {
    /// Expected monthly total (`2 × per_paycheck` for semimonthly).
    pub monthly_income: Money,
    /// Per-paycheck amount (`monthly_income / 2`).
    pub per_paycheck: Money,
    /// `true` when a positive semimonthly expectation is configured.
    pub configured: bool,
}

/// Full settings payload rendered on the Budget & Account Settings screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetSettingsDto {
    /// Currently selected budget version id (empty if no budget exists yet).
    pub budget_id: String,
    /// Selected budget version name (empty if no budget exists yet).
    pub budget_name: String,
    /// First date the selected version takes effect (ISO `YYYY-MM-DD`).
    pub effective_from: String,
    /// Optional inclusive end date of the selected version (ISO `YYYY-MM-DD`).
    pub effective_to: Option<String>,
    /// All budget versions owned by the user, newest effective date first.
    pub versions: Vec<BudgetVersionSummaryDto>,
    /// Expected monthly income configuration.
    pub income: IncomeSettingDto,
    /// All categories in the selected budget version, in `sort_order`.
    pub categories: Vec<BudgetCategorySettingDto>,
}

/// Wire request to update one category's monthly budget & assumed-expense flag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCategorySettingRequest {
    /// Target category id (UUID string).
    pub category_id: String,
    /// New monthly budgeted amount (`>= $0.00`, exact cents).
    pub amount: Money,
    /// Whether this category uses the assumed-expense (`Fixed`) placeholder.
    pub is_assumed_expense: bool,
    /// Optional expected bill count (`1..=31`, only meaningful when
    /// `is_assumed_expense` is `true`).
    pub expected_bills: Option<i32>,
}

/// Wire request to add a new monthly category to a budget version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddCategoryRequest {
    /// Target budget version id (`None` defaults to the open-ended current version).
    pub budget_id: Option<String>,
    /// Display name (trimmed, 1..=80 chars, unique among active categories in budget).
    pub name: String,
    /// Monthly budgeted amount (`>= $0.00`, exact cents).
    pub amount: Money,
    /// Whether this category uses the assumed-expense (`Fixed`) placeholder.
    pub is_assumed_expense: bool,
    /// Optional expected bill count (`1..=31`, only meaningful when
    /// `is_assumed_expense` is `true`).
    pub expected_bills: Option<i32>,
    /// When `true`, sets `effective_until` to the end of the current month so
    /// this custom category appears only for one month and auto-retires next month.
    #[serde(default)]
    pub one_month_only: bool,
}

/// Wire request to start a new dated budget version (e.g. a yearly March budget).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartNewBudgetRequest {
    /// Display name for the new budget version (e.g. `"2027 Budget"`).
    pub name: String,
    /// Calendar year the new budget starts (effective the 1st of this month).
    pub effective_year: i32,
    /// Calendar month (`1..=12`) the new budget starts.
    pub effective_month: u32,
}

/// Load the authenticated user's budget categories, budget version list, and
/// expected monthly income configuration (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on malformed/unowned `budget_id`;
/// HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn get_budget_settings(
    budget_id: Option<String>,
) -> Result<BudgetSettingsDto, dioxus::prelude::ServerFnError> {
    use budget_domain::ids::BudgetId;

    use crate::server_state::{MonthViewState, SettingsState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let month_view = MonthViewState::extract().await?;
    let settings = SettingsState::extract().await?;
    settings.ensure_loaded(user.id()).await;

    let requested_id = match budget_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(BudgetId::new(parse_uuid(raw, "budget_id")?)),
        None => None,
    };

    load_budget_settings_for_user(
        user.id(),
        requested_id,
        month_view.budgets.as_ref(),
        settings.paychecks.as_ref(),
    )
    .await
}

/// Persist the authenticated user's expected monthly income (semimonthly, 2
/// equal paychecks/month) and immediately update the live `IncomeExpectation`
/// (`BUDGET-AUTH-GATE-1`, `BUDGET-MONEY-1`).
///
/// Passing `$0.00` clears the fixed expectation (degrading to actual-tracking).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on negative, sub-cent, or
/// odd-cent amounts; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn save_monthly_income(
    monthly_income: Money,
) -> Result<IncomeSettingDto, dioxus::prelude::ServerFnError> {
    use std::sync::Arc;

    use budget_app_services::{ConfigDrivenIncomeExpectation, IncomeExpectation};
    use budget_domain::enums::{IncomeMode, PaycheckType, SurplusRouting};
    use budget_domain::ids::PaycheckConfigId;
    use budget_domain::paycheck_config::PaycheckConfig;

    use crate::server_state::SettingsState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let settings = SettingsState::extract().await?;

    let (per_paycheck, monthly_override) = split_semimonthly_income(monthly_income)?;
    let existing = settings
        .paychecks
        .find_for_user(user.id())
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    let config = match existing {
        Some(mut cfg) => {
            cfg.income_mode = IncomeMode::PerPaycheck;
            cfg.paycheck_type = PaycheckType::Semimonthly;
            cfg.amount = per_paycheck;
            cfg.monthly_amount_override = monthly_override;
            cfg
        }
        None => PaycheckConfig {
            id: PaycheckConfigId::generate(),
            user_id: user.id(),
            income_mode: IncomeMode::PerPaycheck,
            paycheck_type: PaycheckType::Semimonthly,
            amount: per_paycheck,
            anchor_date: home_today(),
            surplus_routing: SurplusRouting::ThisMonth,
            smoothing_buffer: Money::ZERO,
            monthly_amount_override: monthly_override,
        },
    };

    let updated_exp: Arc<dyn IncomeExpectation> = Arc::new(
        ConfigDrivenIncomeExpectation::from_config(&config)
            .map_err(|e| internal_error(&e.to_string()))?,
    );

    settings
        .paychecks
        .save(&config, None)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    settings.live_income.replace(updated_exp);

    Ok(income_dto_from_config(Some(&config)))
}

/// Update one category's monthly budget amount and assumed-expense (`Fixed`)
/// setting (`BUDGET-AUTH-GATE-1`, `BUDGET-MONEY-1`, `BUDGET-ROLLOVER-INTEGRITY-1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on malformed id, unowned
/// category, negative/sub-cent amount, invalid bill count, or toggling the
/// rollover bucket to fixed; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn save_category_setting(
    request: UpdateCategorySettingRequest,
) -> Result<BudgetCategorySettingDto, dioxus::prelude::ServerFnError> {
    use budget_domain::ids::CategoryId;

    use crate::server_state::MonthViewState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let month_view = MonthViewState::extract().await?;

    let cat_id = CategoryId::new(parse_uuid(&request.category_id, "category_id")?);
    let (mut cat, _budget) =
        load_owned_category(user.id(), cat_id, month_view.budgets.as_ref()).await?;

    apply_category_setting_update(
        &mut cat,
        request.amount,
        request.is_assumed_expense,
        request.expected_bills,
    )?;

    month_view
        .budgets
        .save_category(&cat, None)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    Ok(category_to_dto(cat))
}

/// Add a new spending category to an owned budget version (`BUDGET-AUTH-GATE-1`,
/// `BUDGET-MONEY-1`).
///
/// Places the new category cleanly ahead of the rolling `"Other"` bucket so
/// `"Other"` remains last in the envelope table.
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on empty/duplicate name or
/// invalid amount/bill count; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn add_category(
    request: AddCategoryRequest,
) -> Result<BudgetCategorySettingDto, dioxus::prelude::ServerFnError> {
    use budget_domain::ids::BudgetId;

    use crate::server_state::MonthViewState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let month_view = MonthViewState::extract().await?;

    let target_budget = match request
        .budget_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let id = BudgetId::new(parse_uuid(raw, "budget_id")?);
            let b = month_view
                .budgets
                .find_by_id(id)
                .await
                .map_err(|e| internal_error(&e.to_string()))?
                .ok_or_else(|| bad_request("budget version not found"))?;
            if b.user_id != user.id() {
                return Err(bad_request(
                    "budget version does not belong to your account",
                ));
            }
            b
        }
        None => month_view
            .budgets
            .find_current(user.id())
            .await
            .map_err(|e| internal_error(&e.to_string()))?
            .ok_or_else(|| bad_request("no active budget exists for your account"))?,
    };

    let existing = month_view
        .budgets
        .list_categories(target_budget.id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    let (mut new_cat, bumped_rollover) = build_new_category(
        target_budget.id,
        &existing,
        &request.name,
        request.amount,
        request.is_assumed_expense,
        request.expected_bills,
    )?;
    if request.one_month_only {
        new_cat.effective_until = Some(retire_cutoff_date(
            home_today(),
            target_budget.effective_from,
        ));
    }

    if let Some(rollover) = bumped_rollover {
        month_view
            .budgets
            .save_category(&rollover, None)
            .await
            .map_err(|e| internal_error(&e.to_string()))?;
    }
    month_view
        .budgets
        .save_category(&new_cat, None)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    Ok(category_to_dto(new_cat))
}

/// Soft-delete a category so it stays intact for the current month (and all
/// historical months) and drops out starting the following month
/// (`BUDGET-AUTH-GATE-1`, `BUDGET-ROLLOVER-INTEGRITY-1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on malformed id, unowned
/// category, or attempting to retire the rolling `"Other"` bucket; HTTP 500 on
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn retire_category(
    category_id: String,
) -> Result<BudgetCategorySettingDto, dioxus::prelude::ServerFnError> {
    use budget_domain::ids::CategoryId;

    use crate::server_state::MonthViewState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let month_view = MonthViewState::extract().await?;

    let cat_id = CategoryId::new(parse_uuid(&category_id, "category_id")?);
    let (mut cat, budget) =
        load_owned_category(user.id(), cat_id, month_view.budgets.as_ref()).await?;

    if cat.is_rollover_bucket {
        return Err(bad_request(
            "the rolling Other bucket cannot be retired (required for monthly rollover)",
        ));
    }

    cat.effective_until = Some(retire_cutoff_date(home_today(), budget.effective_from));

    month_view
        .budgets
        .save_category(&cat, None)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    Ok(category_to_dto(cat))
}

/// Undo a category soft-delete (`effective_until = None`) so the category
/// remains active in upcoming months (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on malformed/unowned id;
/// HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn restore_category(
    category_id: String,
) -> Result<BudgetCategorySettingDto, dioxus::prelude::ServerFnError> {
    use budget_domain::ids::CategoryId;

    use crate::server_state::MonthViewState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let month_view = MonthViewState::extract().await?;

    let cat_id = CategoryId::new(parse_uuid(&category_id, "category_id")?);
    let (mut cat, _budget) =
        load_owned_category(user.id(), cat_id, month_view.budgets.as_ref()).await?;

    cat.effective_until = None;

    month_view
        .budgets
        .save_category(&cat, None)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    Ok(category_to_dto(cat))
}

/// Start a new dated budget version (e.g. a yearly March budget) atomically:
/// closes the current open-ended budget on `effective_from - 1 day`, creates
/// the new version effective `YYYY-MM-01`, and clones all active categories
/// preserving `category_key` lineage while omitting retired categories
/// (`BUDGET-AUTH-GATE-1`, `SERVICE-TX-1`, `SPEC §4.1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on invalid name/date or non-future
/// start month; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn start_new_budget_version(
    request: StartNewBudgetRequest,
) -> Result<BudgetSettingsDto, dioxus::prelude::ServerFnError> {
    use budget_domain::uow::UowProviderExt;
    use chrono::Utc;

    use crate::server_state::{MonthViewState, SettingsState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let month_view = MonthViewState::extract().await?;
    let settings = SettingsState::extract().await?;

    let prev_budget = month_view
        .budgets
        .find_current(user.id())
        .await
        .map_err(|e| internal_error(&e.to_string()))?
        .ok_or_else(|| bad_request("no current budget exists to version from"))?;

    let prev_categories = month_view
        .budgets
        .list_categories(prev_budget.id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    let (closed_prev, new_budget, cloned_categories) = plan_new_budget_version(
        &prev_budget,
        &prev_categories,
        &request.name,
        request.effective_year,
        request.effective_month,
        home_today(),
        Utc::now(),
    )?;

    let new_budget_id = new_budget.id;
    let budgets_repo = std::sync::Arc::clone(&month_view.budgets);
    settings
        .uow
        .run(move |uow| {
            Box::pin(async move {
                budgets_repo.save(&closed_prev, Some(uow)).await?;
                budgets_repo.save(&new_budget, Some(uow)).await?;
                for cat in &cloned_categories {
                    budgets_repo.save_category(cat, Some(uow)).await?;
                }
                Ok(())
            })
        })
        .await
        .map_err(|e| internal_error(&e.to_string()))?;

    load_budget_settings_for_user(
        user.id(),
        Some(new_budget_id),
        month_view.budgets.as_ref(),
        settings.paychecks.as_ref(),
    )
    .await
}

// ---------------------------------------------------------------------------
// Server-side helpers & pure validation/planning logic (unit-tested below)
// ---------------------------------------------------------------------------

#[cfg(feature = "server")]
async fn load_budget_settings_for_user(
    user_id: budget_domain::ids::UserId,
    requested_budget_id: Option<budget_domain::ids::BudgetId>,
    budgets: &dyn budget_domain::repositories::BudgetRepository,
    paychecks: &dyn budget_domain::repositories::PaycheckConfigRepository,
) -> Result<BudgetSettingsDto, dioxus::prelude::ServerFnError> {
    let (all_versions, paycheck_opt) = tokio::try_join!(
        async {
            budgets
                .list_for_user(user_id)
                .await
                .map_err(|e| internal_error(&e.to_string()))
        },
        async {
            paychecks
                .find_for_user(user_id)
                .await
                .map_err(|e| internal_error(&e.to_string()))
        },
    )?;

    let selected = match requested_budget_id {
        Some(target_id) => Some(
            all_versions
                .iter()
                .find(|b| b.id == target_id)
                .cloned()
                .ok_or_else(|| bad_request("budget version not found for your account"))?,
        ),
        None => all_versions
            .iter()
            .find(|b| b.is_current())
            .or_else(|| all_versions.first())
            .cloned(),
    };

    let versions: Vec<BudgetVersionSummaryDto> = all_versions
        .into_iter()
        .map(|b| BudgetVersionSummaryDto {
            id: b.id.to_string(),
            name: b.name,
            effective_from: b.effective_from.format("%Y-%m-%d").to_string(),
            effective_to: b.effective_to.map(|d| d.format("%Y-%m-%d").to_string()),
            is_current: b.effective_to.is_none(),
        })
        .collect();

    let (budget_id, budget_name, effective_from, effective_to, categories) = match selected {
        Some(b) => {
            let cats = budgets
                .list_categories(b.id)
                .await
                .map_err(|e| internal_error(&e.to_string()))?;
            (
                b.id.to_string(),
                b.name,
                b.effective_from.format("%Y-%m-%d").to_string(),
                b.effective_to.map(|d| d.format("%Y-%m-%d").to_string()),
                cats.into_iter().map(category_to_dto).collect(),
            )
        }
        None => (
            String::new(),
            String::new(),
            String::new(),
            None,
            Vec::new(),
        ),
    };

    Ok(BudgetSettingsDto {
        budget_id,
        budget_name,
        effective_from,
        effective_to,
        versions,
        income: income_dto_from_config(paycheck_opt.as_ref()),
        categories,
    })
}

#[cfg(feature = "server")]
async fn load_owned_category(
    user_id: budget_domain::ids::UserId,
    cat_id: budget_domain::ids::CategoryId,
    budgets: &dyn budget_domain::repositories::BudgetRepository,
) -> Result<(budget_domain::Category, budget_domain::Budget), dioxus::prelude::ServerFnError> {
    let cat = budgets
        .find_category(cat_id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?
        .ok_or_else(|| bad_request("category not found"))?;
    let budget = budgets
        .find_by_id(cat.budget_id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?
        .ok_or_else(|| bad_request("category budget not found"))?;
    if budget.user_id != user_id {
        return Err(bad_request("category does not belong to your account"));
    }
    Ok((cat, budget))
}

#[cfg(feature = "server")]
fn category_to_dto(c: budget_domain::Category) -> BudgetCategorySettingDto {
    use budget_domain::enums::CategoryGrp;

    BudgetCategorySettingDto {
        id: c.id.to_string(),
        name: c.name,
        amount: c.amount,
        is_assumed_expense: matches!(c.grp, CategoryGrp::Fixed),
        is_rollover: c.is_rollover_bucket,
        expected_bills: c.expected_bills,
        sort_order: c.sort_order,
        effective_until: c.effective_until.map(|d| d.format("%Y-%m-%d").to_string()),
    }
}

#[cfg(feature = "server")]
fn income_dto_from_config(
    cfg: Option<&budget_domain::paycheck_config::PaycheckConfig>,
) -> IncomeSettingDto {
    match cfg.and_then(|c| c.amount) {
        Some(per) if per.is_positive() => IncomeSettingDto {
            monthly_income: cfg
                .and_then(|c| c.monthly_amount_override)
                .filter(budget_domain::Money::is_positive)
                .unwrap_or(per + per),
            per_paycheck: per,
            configured: true,
        },
        _ => match cfg.and_then(|c| c.monthly_amount_override) {
            Some(exact) if exact.is_positive() => IncomeSettingDto {
                monthly_income: exact,
                per_paycheck: Money::ZERO,
                configured: true,
            },
            _ => IncomeSettingDto {
                monthly_income: Money::ZERO,
                per_paycheck: Money::ZERO,
                configured: false,
            },
        },
    }
}

/// Validate a non-negative, exact-cent monthly income (capped at `$100M` to
/// prevent overflow) and return `(per_paycheck, monthly_amount_override)`
/// (`BUDGET-MONEY-1`).
///
/// Odd-cent monthly net pay (e.g. `$5,836.03` when two semimonthly paychecks
/// are unequal due to commuter benefit deductions) stores the exact monthly
/// total in `monthly_amount_override` alongside the rounded half for display.
#[cfg(feature = "server")]
fn split_semimonthly_income(
    monthly_income: Money,
) -> Result<(Option<Money>, Option<Money>), dioxus::prelude::ServerFnError> {
    use rust_decimal::Decimal;

    const MAX_MONTHLY_DOLLARS: i64 = 100_000_000;

    let rounded = monthly_income.round_to_cents();
    if rounded != monthly_income {
        return Err(bad_request(
            "monthly income must have at most 2 decimal places",
        ));
    }
    if rounded.is_negative() {
        return Err(bad_request("monthly income cannot be negative"));
    }
    if rounded.as_decimal() > Decimal::from(MAX_MONTHLY_DOLLARS) {
        return Err(bad_request("monthly income exceeds supported maximum"));
    }
    if rounded.is_zero() {
        return Ok((None, None));
    }

    let half_dec = (rounded.as_decimal() / Decimal::from(2)).round_dp(2);
    let override_monthly = if half_dec * Decimal::from(2) == rounded.as_decimal() {
        None
    } else {
        Some(rounded)
    };
    Ok((Some(Money::from_decimal(half_dec)), override_monthly))
}

/// Apply validated budget amount + assumed-expense (`Fixed` vs `Discretionary`)
/// changes to a [`budget_domain::Category`].
#[cfg(feature = "server")]
fn apply_category_setting_update(
    cat: &mut budget_domain::Category,
    amount: Money,
    is_assumed_expense: bool,
    expected_bills: Option<i32>,
) -> Result<(), dioxus::prelude::ServerFnError> {
    use budget_domain::enums::{CategoryGrp, SettleType};
    use rust_decimal::Decimal;

    const MAX_CATEGORY_DOLLARS: i64 = 100_000_000;

    let rounded = amount.round_to_cents();
    if rounded != amount {
        return Err(bad_request(
            "category budget must have at most 2 decimal places",
        ));
    }
    if rounded.is_negative() {
        return Err(bad_request("category budget cannot be negative"));
    }
    if rounded.as_decimal() > Decimal::from(MAX_CATEGORY_DOLLARS) {
        return Err(bad_request("category budget exceeds supported maximum"));
    }
    if cat.is_rollover_bucket && is_assumed_expense {
        return Err(bad_request(
            "the rolling Other bucket cannot be an assumed-expense fixed category",
        ));
    }

    cat.amount = rounded;
    if is_assumed_expense {
        cat.grp = CategoryGrp::Fixed;
        match expected_bills {
            Some(n) if !(1..=31).contains(&n) => {
                return Err(bad_request("expected bills must be between 1 and 31"));
            }
            Some(n) if n > 1 => {
                cat.settle_type = Some(SettleType::FlexibleSet);
                cat.expected_bills = Some(n);
            }
            _ => {
                cat.settle_type = Some(SettleType::TrueSet);
                cat.expected_bills = None;
            }
        }
    } else {
        cat.grp = CategoryGrp::Discretionary;
        cat.settle_type = None;
        cat.expected_bills = None;
    }

    Ok(())
}

/// Build and validate a brand-new monthly category, placing it cleanly ahead of
/// the rolling `"Other"` bucket (bumping `"Other"`'s `sort_order` if needed).
#[cfg(feature = "server")]
fn build_new_category(
    budget_id: budget_domain::ids::BudgetId,
    existing: &[budget_domain::Category],
    raw_name: &str,
    amount: Money,
    is_assumed_expense: bool,
    expected_bills: Option<i32>,
) -> Result<
    (budget_domain::Category, Option<budget_domain::Category>),
    dioxus::prelude::ServerFnError,
> {
    use budget_domain::Category;
    use budget_domain::enums::{Cadence, CategoryGrp};
    use budget_domain::ids::{CategoryId, CategoryKey};

    let name = raw_name.trim();
    if name.is_empty() {
        return Err(bad_request("category name cannot be empty"));
    }
    if name.chars().count() > 80 {
        return Err(bad_request("category name must be 80 characters or fewer"));
    }

    let duplicate = existing
        .iter()
        .any(|c| c.effective_until.is_none() && c.name.trim().eq_ignore_ascii_case(name));
    if duplicate {
        return Err(bad_request(&format!(
            "an active category named '{name}' already exists in this budget"
        )));
    }

    let next_sort = existing
        .iter()
        .filter(|c| !c.is_rollover_bucket)
        .map(|c| c.sort_order)
        .max()
        .map_or(1, |m| m.saturating_add(1));

    let bumped_rollover = existing
        .iter()
        .find(|c| c.is_rollover_bucket && c.sort_order <= next_sort)
        .cloned()
        .map(|mut rollover| {
            rollover.sort_order = next_sort.saturating_add(10);
            rollover
        });

    let mut cat = Category {
        id: CategoryId::generate(),
        budget_id,
        category_key: CategoryKey::generate(),
        name: name.to_owned(),
        amount: Money::ZERO,
        grp: CategoryGrp::Discretionary,
        settle_type: None,
        expected_bills: None,
        is_rollover_bucket: false,
        cadence: Cadence::Monthly,
        period_months: None,
        fund_balance: Money::ZERO,
        next_due_date: None,
        sort_order: next_sort,
        effective_until: None,
    };
    apply_category_setting_update(&mut cat, amount, is_assumed_expense, expected_bills)?;

    Ok((cat, bumped_rollover))
}

/// Inclusive last calendar day of `(year, month)`.
#[cfg(feature = "server")]
fn last_day_of_month(year: i32, month: u32) -> chrono::NaiveDate {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let next_first = chrono::NaiveDate::from_ymd_opt(next_year, next_month, 1)
        .unwrap_or_else(|| chrono::NaiveDate::from_ymd_opt(year, month, 1).unwrap_or_default());
    next_first.pred_opt().unwrap_or(next_first)
}

/// Compute the inclusive `effective_until` cutoff when retiring a category.
///
/// - For a currently active budget (`budget_effective_from <= today`), returns
///   the **last day of the current month** so the category stays intact all
///   month and disappears starting the 1st of next month.
/// - For a scheduled future budget (`budget_effective_from > today`), returns
///   `budget_effective_from - 1 day` so it is excluded once that version starts.
#[cfg(feature = "server")]
fn retire_cutoff_date(
    today: chrono::NaiveDate,
    budget_effective_from: chrono::NaiveDate,
) -> chrono::NaiveDate {
    use chrono::Datelike;

    if budget_effective_from > today {
        budget_effective_from
            .pred_opt()
            .unwrap_or(budget_effective_from)
    } else {
        last_day_of_month(today.year(), today.month())
    }
}

/// Plan the atomic transition from `prev_budget` to a new dated budget version
/// starting on `(effective_year, effective_month, 1)`.
///
/// - Closes `prev_budget` on `new_from - 1 day`.
/// - Clones all categories active on `new_from` (automatically dropping
///   soft-deleted categories whose `effective_until < new_from`), preserving
///   `category_key` lineage and giving each a fresh `CategoryId`.
#[cfg(feature = "server")]
fn plan_new_budget_version(
    prev_budget: &budget_domain::Budget,
    prev_categories: &[budget_domain::Category],
    raw_name: &str,
    effective_year: i32,
    effective_month: u32,
    today: chrono::NaiveDate,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<
    (
        budget_domain::Budget,
        budget_domain::Budget,
        Vec<budget_domain::Category>,
    ),
    dioxus::prelude::ServerFnError,
> {
    use budget_domain::Budget;
    use budget_domain::ids::{BudgetId, CategoryId};
    use chrono::{Datelike, NaiveDate};

    let name = raw_name.trim();
    if name.is_empty() {
        return Err(bad_request("budget name cannot be empty"));
    }
    if name.chars().count() > 80 {
        return Err(bad_request("budget name must be 80 characters or fewer"));
    }
    if !(1..=12).contains(&effective_month) || !(2020..=2100).contains(&effective_year) {
        return Err(bad_request("invalid effective month or year"));
    }
    let Some(new_from) = NaiveDate::from_ymd_opt(effective_year, effective_month, 1) else {
        return Err(bad_request("invalid effective start date"));
    };

    let current_month_first =
        NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
    if new_from <= current_month_first {
        return Err(bad_request(
            "new budget version must start on the 1st of a future month (leaving current & past months frozen)",
        ));
    }
    if new_from <= prev_budget.effective_from {
        return Err(bad_request(&format!(
            "new budget version must start after current version's start date ({})",
            prev_budget.effective_from
        )));
    }

    let prev_end = new_from
        .pred_opt()
        .ok_or_else(|| bad_request("invalid effective date boundary"))?;

    let mut closed_prev = prev_budget.clone();
    closed_prev.effective_to = Some(prev_end);

    let new_budget = Budget {
        id: BudgetId::generate(),
        user_id: prev_budget.user_id,
        name: name.to_owned(),
        effective_from: new_from,
        effective_to: None,
        created_at: now,
    };

    let cloned_categories: Vec<budget_domain::Category> = prev_categories
        .iter()
        .filter(|c| c.is_rollover_bucket || c.is_active_on(new_from))
        .map(|c| {
            let mut next = c.clone();
            next.id = CategoryId::generate();
            next.budget_id = new_budget.id;
            next.effective_until = None;
            next
        })
        .collect();

    if !cloned_categories.iter().any(|c| c.is_rollover_bucket) {
        return Err(bad_request(
            "current budget is missing its rolling Other bucket; cannot clone version",
        ));
    }

    Ok((closed_prev, new_budget, cloned_categories))
}

#[cfg(feature = "server")]
fn home_today() -> chrono::NaiveDate {
    use chrono::TimeZone;
    chrono_tz::America::New_York
        .from_utc_datetime(&chrono::Utc::now().naive_utc())
        .date_naive()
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

#[cfg(all(test, feature = "server"))]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use std::str::FromStr;

    use budget_domain::enums::{Cadence, CategoryGrp, SettleType};
    use budget_domain::ids::{BudgetId, CategoryId, CategoryKey, UserId};
    use budget_domain::{Budget, Category};
    use chrono::{NaiveDate, Utc};
    use rust_decimal::Decimal;

    use super::*;

    fn money(s: &str) -> Money {
        Money::from_decimal(Decimal::from_str(s).expect("decimal"))
    }

    fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("valid date")
    }

    fn sample_category(name: &str, is_rollover: bool, sort_order: i32) -> Category {
        Category {
            id: CategoryId::generate(),
            budget_id: BudgetId::generate(),
            category_key: CategoryKey::generate(),
            name: name.to_owned(),
            amount: money("500.00"),
            grp: CategoryGrp::Discretionary,
            settle_type: None,
            expected_bills: None,
            is_rollover_bucket: is_rollover,
            cadence: Cadence::Monthly,
            period_months: None,
            fund_balance: Money::ZERO,
            next_due_date: None,
            sort_order,
            effective_until: None,
        }
    }

    #[test]
    fn split_semimonthly_income_supports_even_and_exact_odd_cent_monthly_override() {
        assert_eq!(
            split_semimonthly_income(money("6000.00")).expect("even"),
            (Some(money("3000.00")), None)
        );
        assert_eq!(
            split_semimonthly_income(money("6500.50")).expect("even cents"),
            (Some(money("3250.25")), None)
        );
        assert_eq!(
            split_semimonthly_income(money("5836.03")).expect("odd cents uses override"),
            (Some(money("2918.02")), Some(money("5836.03")))
        );
        assert_eq!(
            split_semimonthly_income(money("0.00")).expect("zero clears"),
            (None, None)
        );
        assert!(split_semimonthly_income(money("-100.00")).is_err());
        assert!(split_semimonthly_income(money("100.005")).is_err());
    }

    #[test]
    fn apply_category_setting_update_toggles_assumed_expense_and_guards_rollover() {
        let mut groceries = sample_category("Groceries", false, 1);
        apply_category_setting_update(&mut groceries, money("550.00"), true, None).expect("ok");
        assert_eq!(groceries.amount, money("550.00"));
        assert_eq!(groceries.grp, CategoryGrp::Fixed);
        assert_eq!(groceries.settle_type, Some(SettleType::TrueSet));
        assert_eq!(groceries.expected_bills, None);

        apply_category_setting_update(&mut groceries, money("220.00"), true, Some(2)).expect("ok");
        assert_eq!(groceries.settle_type, Some(SettleType::FlexibleSet));
        assert_eq!(groceries.expected_bills, Some(2));

        apply_category_setting_update(&mut groceries, money("220.00"), false, Some(2)).expect("ok");
        assert_eq!(groceries.grp, CategoryGrp::Discretionary);
        assert_eq!(groceries.settle_type, None);
        assert_eq!(groceries.expected_bills, None);

        assert!(
            apply_category_setting_update(&mut groceries, money("220.00"), true, Some(0)).is_err()
        );
        assert!(
            apply_category_setting_update(&mut groceries, money("-1.00"), false, None).is_err()
        );
        assert!(
            apply_category_setting_update(&mut groceries, money("1.005"), false, None).is_err()
        );

        let mut other = sample_category("Other", true, 10);
        assert!(apply_category_setting_update(&mut other, money("400.00"), true, None).is_err());
        apply_category_setting_update(&mut other, money("450.00"), false, None).expect("ok");
        assert_eq!(other.amount, money("450.00"));
    }

    #[test]
    fn build_new_category_places_before_rollover_and_rejects_duplicates() {
        let budget_id = BudgetId::generate();
        let existing = vec![
            sample_category("Rent", false, 1),
            sample_category("Other", true, 2),
        ];

        let (gym, bumped) = build_new_category(
            budget_id,
            &existing,
            "  Planet Fitness ",
            money("20.00"),
            true,
            None,
        )
        .expect("valid new category");
        assert_eq!(gym.name, "Planet Fitness");
        assert_eq!(gym.amount, money("20.00"));
        assert_eq!(gym.grp, CategoryGrp::Fixed);
        assert_eq!(gym.sort_order, 2);
        assert!(gym.effective_until.is_none());
        let bumped_other = bumped.expect("rollover sort_order bumped after new category");
        assert!(bumped_other.sort_order > gym.sort_order);

        // Case-insensitive duplicate rejected; empty name rejected.
        assert!(
            build_new_category(budget_id, &existing, "rent", money("10.00"), false, None).is_err()
        );
        assert!(
            build_new_category(budget_id, &existing, "   ", money("10.00"), false, None).is_err()
        );
    }

    #[test]
    fn retire_cutoff_date_ends_current_month_or_precedes_future_budget() {
        // Active budget in December 2026 -> stays active through Dec 31, 2026.
        assert_eq!(
            retire_cutoff_date(ymd(2026, 12, 3), ymd(2026, 12, 1)),
            ymd(2026, 12, 31)
        );
        // Active budget in leap-year February 2028 -> Feb 29, 2028.
        assert_eq!(
            retire_cutoff_date(ymd(2028, 2, 10), ymd(2027, 3, 1)),
            ymd(2028, 2, 29)
        );
        // Scheduled future budget starting Mar 1, 2027 -> cutoff Feb 28, 2027.
        assert_eq!(
            retire_cutoff_date(ymd(2026, 12, 3), ymd(2027, 3, 1)),
            ymd(2027, 2, 28)
        );
    }

    #[test]
    fn plan_new_budget_version_closes_prior_clones_active_and_drops_retired() {
        let user_id = UserId::generate();
        let prev_budget = Budget {
            id: BudgetId::generate(),
            user_id,
            name: "2026 Budget".to_owned(),
            effective_from: ymd(2026, 12, 1),
            effective_to: None,
            created_at: Utc::now(),
        };
        let mut retired_gym = sample_category("Old Gym", false, 1);
        retired_gym.effective_until = Some(ymd(2026, 12, 31));
        let groceries = sample_category("Groceries", false, 2);
        let groceries_key = groceries.category_key;
        let other = sample_category("Other", true, 10);

        let (closed_prev, new_budget, cloned) = plan_new_budget_version(
            &prev_budget,
            &[retired_gym, groceries, other],
            "2027 Budget",
            2027,
            3,
            ymd(2026, 12, 3),
            Utc::now(),
        )
        .expect("valid version transition");

        assert_eq!(closed_prev.effective_to, Some(ymd(2027, 2, 28)));
        assert_eq!(new_budget.name, "2027 Budget");
        assert_eq!(new_budget.effective_from, ymd(2027, 3, 1));
        assert!(new_budget.effective_to.is_none());

        // Retired gym dropped; Groceries + Other cloned with fresh IDs and preserved category_key.
        assert_eq!(cloned.len(), 2);
        let cloned_groc = cloned.iter().find(|c| c.name == "Groceries").unwrap();
        assert_eq!(cloned_groc.budget_id, new_budget.id);
        assert_eq!(cloned_groc.category_key, groceries_key);
        assert!(cloned_groc.effective_until.is_none());
        assert!(cloned.iter().any(|c| c.is_rollover_bucket));

        // Rejects current or past month start dates.
        assert!(
            plan_new_budget_version(
                &prev_budget,
                &[],
                "Bad Budget",
                2026,
                12,
                ymd(2026, 12, 3),
                Utc::now(),
            )
            .is_err()
        );
    }
}
