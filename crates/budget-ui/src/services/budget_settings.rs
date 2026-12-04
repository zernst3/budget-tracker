//! Budget & income settings server functions (`BUDGET-AUTH-GATE-1`,
//! `BUDGET-MONEY-1`, `BUDGET-ROLLOVER-INTEGRITY-1`, `SPEC §4.2`, `§4.8`).
//!
//! Lets the authenticated user:
//!   - read and update their **Expected Monthly Income** (semimonthly, 2 equal
//!     paychecks/month), immediately refreshing the live `IncomeExpectation` used
//!     by both the Ledger `Income − Expenses` summary and month rollover; and
//!   - read and update every category's monthly budgeted `$` amount and
//!     **"Assumed expense"** (`CategoryGrp::Fixed` placeholder vs
//!     `CategoryGrp::Discretionary`) flag.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use budget_domain::Money;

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
    /// assumed-expense fixed).
    pub is_rollover: bool,
    /// Optional number of expected bills per month (e.g. `2` for Utilities).
    pub expected_bills: Option<i32>,
    /// Display order within the budget version.
    pub sort_order: i32,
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
    /// Active budget version name (empty if no budget exists yet).
    pub budget_name: String,
    /// Expected monthly income configuration.
    pub income: IncomeSettingDto,
    /// All categories in the active budget version, in `sort_order`.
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

/// Load the authenticated user's active budget categories and expected monthly
/// income configuration (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn get_budget_settings() -> Result<BudgetSettingsDto, dioxus::prelude::ServerFnError> {
    use budget_domain::enums::CategoryGrp;

    use crate::server_state::{MonthViewState, SettingsState};
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let month_view = MonthViewState::extract().await?;
    let settings = SettingsState::extract().await?;
    settings.ensure_loaded(user.id()).await;

    // Independent reads run concurrently (ARCH-PARALLEL-INDEPENDENT-1).
    let (budget_opt, paycheck_opt) = tokio::try_join!(
        async {
            month_view
                .budgets
                .find_current(user.id())
                .await
                .map_err(|e| internal_error(&e.to_string()))
        },
        async {
            settings
                .paychecks
                .find_for_user(user.id())
                .await
                .map_err(|e| internal_error(&e.to_string()))
        },
    )?;

    let (budget_name, categories) = match budget_opt {
        Some(b) => {
            let cats = month_view
                .budgets
                .list_categories(b.id)
                .await
                .map_err(|e| internal_error(&e.to_string()))?;
            let dtos = cats
                .into_iter()
                .map(|c| BudgetCategorySettingDto {
                    id: c.id.to_string(),
                    name: c.name,
                    amount: c.amount,
                    is_assumed_expense: matches!(c.grp, CategoryGrp::Fixed),
                    is_rollover: c.is_rollover_bucket,
                    expected_bills: c.expected_bills,
                    sort_order: c.sort_order,
                })
                .collect();
            (b.name, dtos)
        }
        None => (String::new(), Vec::new()),
    };

    let income = income_dto_from_config(paycheck_opt.as_ref());
    Ok(BudgetSettingsDto {
        budget_name,
        income,
        categories,
    })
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

    let per_paycheck = split_semimonthly_income(monthly_income)?;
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
        },
    };

    // Build directly from the saved config so we never make an extra DB
    // round-trip or silently downgrade to UnwiredIncomeStub on a read glitch.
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
    use budget_domain::enums::CategoryGrp;
    use budget_domain::ids::CategoryId;

    use crate::server_state::MonthViewState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let month_view = MonthViewState::extract().await?;

    let cat_id = CategoryId::new(parse_uuid(&request.category_id, "category_id")?);
    let budget = month_view
        .budgets
        .find_current(user.id())
        .await
        .map_err(|e| internal_error(&e.to_string()))?
        .ok_or_else(|| bad_request("no active budget exists for your account"))?;

    let cats = month_view
        .budgets
        .list_categories(budget.id)
        .await
        .map_err(|e| internal_error(&e.to_string()))?;
    let mut cat = cats
        .into_iter()
        .find(|c| c.id == cat_id)
        .ok_or_else(|| bad_request("category does not belong to your active budget"))?;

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

    Ok(BudgetCategorySettingDto {
        id: cat.id.to_string(),
        name: cat.name,
        amount: cat.amount,
        is_assumed_expense: matches!(cat.grp, CategoryGrp::Fixed),
        is_rollover: cat.is_rollover_bucket,
        expected_bills: cat.expected_bills,
        sort_order: cat.sort_order,
    })
}

// ---------------------------------------------------------------------------
// Pure server-side validation & mapping helpers (unit-tested below)
// ---------------------------------------------------------------------------

#[cfg(feature = "server")]
fn income_dto_from_config(
    cfg: Option<&budget_domain::paycheck_config::PaycheckConfig>,
) -> IncomeSettingDto {
    match cfg.and_then(|c| c.amount) {
        Some(per) if per.is_positive() => IncomeSettingDto {
            monthly_income: per + per,
            per_paycheck: per,
            configured: true,
        },
        _ => IncomeSettingDto {
            monthly_income: Money::ZERO,
            per_paycheck: Money::ZERO,
            configured: false,
        },
    }
}

/// Validate a non-negative, exact-cent monthly income (capped at `$100M` to
/// prevent overflow) and split it evenly across 2 semimonthly paychecks
/// (`BUDGET-MONEY-1`).
#[cfg(feature = "server")]
fn split_semimonthly_income(
    monthly_income: Money,
) -> Result<Option<Money>, dioxus::prelude::ServerFnError> {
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
        return Ok(None);
    }

    let half_dec = (rounded.as_decimal() / Decimal::from(2)).round_dp(2);
    if half_dec * Decimal::from(2) != rounded.as_decimal() {
        return Err(bad_request(
            "monthly income must split evenly across 2 paychecks (even cents, e.g. $6,000.00)",
        ));
    }
    Ok(Some(Money::from_decimal(half_dec)))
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

    let rounded = amount.round_to_cents();
    if rounded != amount {
        return Err(bad_request(
            "category budget must have at most 2 decimal places",
        ));
    }
    if rounded.is_negative() {
        return Err(bad_request("category budget cannot be negative"));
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

    use budget_domain::Category;
    use budget_domain::enums::{Cadence, CategoryGrp, SettleType};
    use budget_domain::ids::{BudgetId, CategoryId, CategoryKey};
    use rust_decimal::Decimal;

    use super::*;

    fn money(s: &str) -> Money {
        Money::from_decimal(Decimal::from_str(s).expect("decimal"))
    }

    fn sample_category(name: &str, is_rollover: bool) -> Category {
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
            sort_order: 1,
        }
    }

    #[test]
    fn split_semimonthly_income_validates_cents_and_splits_evenly() {
        assert_eq!(
            split_semimonthly_income(money("6000.00")).expect("even"),
            Some(money("3000.00"))
        );
        assert_eq!(
            split_semimonthly_income(money("6500.50")).expect("even cents"),
            Some(money("3250.25"))
        );
        assert_eq!(
            split_semimonthly_income(money("0.00")).expect("zero clears"),
            None
        );
        assert!(split_semimonthly_income(money("6000.01")).is_err());
        assert!(split_semimonthly_income(money("-100.00")).is_err());
        assert!(split_semimonthly_income(money("100.005")).is_err());
    }

    #[test]
    fn apply_category_setting_update_toggles_assumed_expense_and_guards_rollover() {
        let mut groceries = sample_category("Groceries", false);
        apply_category_setting_update(&mut groceries, money("550.00"), true, None).expect("ok");
        assert_eq!(groceries.amount, money("550.00"));
        assert_eq!(groceries.grp, CategoryGrp::Fixed);
        assert_eq!(groceries.settle_type, Some(SettleType::TrueSet));
        assert_eq!(groceries.expected_bills, None);

        // Utilities with 2 bills -> FlexibleSet + expected_bills = Some(2).
        apply_category_setting_update(&mut groceries, money("220.00"), true, Some(2)).expect("ok");
        assert_eq!(groceries.settle_type, Some(SettleType::FlexibleSet));
        assert_eq!(groceries.expected_bills, Some(2));

        // Flip back to discretionary -> clears settle_type & expected_bills.
        apply_category_setting_update(&mut groceries, money("220.00"), false, Some(2)).expect("ok");
        assert_eq!(groceries.grp, CategoryGrp::Discretionary);
        assert_eq!(groceries.settle_type, None);
        assert_eq!(groceries.expected_bills, None);

        // Rejects invalid bill count, negative/sub-cent amount, and rollover -> Fixed.
        assert!(
            apply_category_setting_update(&mut groceries, money("220.00"), true, Some(0)).is_err()
        );
        assert!(
            apply_category_setting_update(&mut groceries, money("-1.00"), false, None).is_err()
        );
        assert!(
            apply_category_setting_update(&mut groceries, money("1.005"), false, None).is_err()
        );

        let mut other = sample_category("Other", true);
        assert!(apply_category_setting_update(&mut other, money("400.00"), true, None).is_err());
        apply_category_setting_update(&mut other, money("450.00"), false, None).expect("ok");
        assert_eq!(other.amount, money("450.00"));
    }
}
