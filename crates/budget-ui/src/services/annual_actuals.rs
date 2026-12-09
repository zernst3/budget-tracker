//! Annual actuals & inflation-adjusted budget planning server function
//! (`BUDGET-AUTH-GATE-1`, `BUDGET-MONEY-1`, `ARCH-PARALLEL-INDEPENDENT-1`).
//!
//! Aggregates all **settled** expense transactions across a calendar year
//! (both backfilled closed historical months and live months) so Zach can
//! review year-end actuals and inflation-adjusted monthly targets before
//! creating a March raise / new-year / mid-year budget version.

use budget_domain::Money;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// One category row in the Annual Actuals planning table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnualCategoryActualDto {
    /// Display name of the category.
    pub category_name: String,
    /// Number of months in `year` with settled activity in this category.
    pub active_months: u32,
    /// Year-to-date settled outflow (positive magnitude).
    pub ytd_actual: Money,
    /// Monthly average settled outflow (`ytd_actual / months_observed`).
    pub monthly_average: Money,
    /// Inflation-adjusted monthly budget target (`monthly_average × (1 + inflation_pct / 100)`).
    pub inflation_adjusted_monthly: Money,
}

/// Complete annual actuals summary returned to the `/account` planning card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnualActualsDto {
    /// Calendar year analyzed.
    pub year: i32,
    /// Distinct years present in the user's month history (descending).
    pub available_years: Vec<i32>,
    /// Number of months with settled activity included in the monthly average.
    pub months_observed: u32,
    /// Formatted inflation percentage applied (e.g. `"3.0"`).
    pub inflation_pct: String,
    /// Per-category rows sorted by descending YTD actual spend.
    pub categories: Vec<AnnualCategoryActualDto>,
    /// Total YTD settled actual expenses across all categories.
    pub total_ytd_actual: Money,
    /// Total monthly average settled expenses.
    pub total_monthly_average: Money,
    /// Total inflation-adjusted monthly target.
    pub total_inflation_adjusted_monthly: Money,
}

/// Load annual settled actuals and inflation-adjusted monthly targets for `year`
/// (`BUDGET-AUTH-GATE-1`, `ARCH-PARALLEL-INDEPENDENT-1`).
///
/// # Errors
/// HTTP 401 when unauthenticated; HTTP 400 on invalid inflation percentage;
/// HTTP 500 on repository failure.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn get_annual_actuals(
    year: i32,
    inflation_pct: String,
) -> Result<AnnualActualsDto, dioxus::prelude::ServerFnError> {
    use std::collections::{BTreeSet, HashMap};
    use std::str::FromStr;

    use budget_app_services::compute_annual_actuals_report;
    use budget_domain::counts_in_actual;
    use rust_decimal::Decimal;

    use crate::server_state::MonthViewState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = MonthViewState::extract().await?;

    let trimmed_inf = inflation_pct.trim();
    let inf_dec = if trimmed_inf.is_empty() {
        Decimal::ZERO
    } else {
        Decimal::from_str(trimmed_inf).map_err(|_| dioxus::prelude::ServerFnError::ServerError {
            message: "inflation percentage must be a valid number (e.g. 3.0)".to_owned(),
            code: 400,
            details: None,
        })?
    };
    if inf_dec < Decimal::from(-50) || inf_dec > Decimal::from(100) {
        return Err(dioxus::prelude::ServerFnError::ServerError {
            message: "inflation percentage must be between -50% and 100%".to_owned(),
            code: 400,
            details: None,
        });
    }

    let (all_months, buffer_financed_ids) = tokio::try_join!(
        async {
            state.months.list_for_user(user.id()).await.map_err(|e| {
                dioxus::prelude::ServerFnError::ServerError {
                    message: e.to_string(),
                    code: 500,
                    details: None,
                }
            })
        },
        async {
            state
                .funds
                .list_buffer_financed_transaction_ids(user.id())
                .await
                .map_err(|e| dioxus::prelude::ServerFnError::ServerError {
                    message: e.to_string(),
                    code: 500,
                    details: None,
                })
        },
    )?;

    let mut years_set: BTreeSet<i32> = all_months.iter().map(|m| m.year).collect();
    years_set.insert(year);
    let available_years: Vec<i32> = years_set.into_iter().rev().collect();

    let year_months: Vec<_> = all_months.into_iter().filter(|m| m.year == year).collect();
    let unique_budgets: Vec<_> = year_months
        .iter()
        .map(|m| m.budget_id)
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();

    // Fetch all months' transactions and distinct budgets' categories concurrently.
    let txn_futs = year_months
        .iter()
        .map(|m| state.transactions.list_for_month(m.id));
    let cat_futs = unique_budgets
        .iter()
        .map(|b_id| state.budgets.list_categories(*b_id));

    let (per_month_txns, per_budget_cats) = tokio::try_join!(
        async {
            futures::future::try_join_all(txn_futs).await.map_err(|e| {
                dioxus::prelude::ServerFnError::ServerError {
                    message: e.to_string(),
                    code: 500,
                    details: None,
                }
            })
        },
        async {
            futures::future::try_join_all(cat_futs).await.map_err(|e| {
                dioxus::prelude::ServerFnError::ServerError {
                    message: e.to_string(),
                    code: 500,
                    details: None,
                }
            })
        },
    )?;

    let mut cat_names: HashMap<budget_domain::CategoryId, String> = HashMap::new();
    for cats in per_budget_cats {
        for c in cats {
            cat_names.insert(c.id, c.name);
        }
    }

    let mut records: Vec<(u32, String, Money)> = Vec::new();
    for (m, txns) in year_months.iter().zip(per_month_txns) {
        let month_u32 = u32::try_from(m.month).unwrap_or(1);
        for t in txns {
            if !counts_in_actual(t.status)
                || t.is_carryover()
                || t.is_transfer
                || t.is_income()
                || t.is_fund_draw
                || t.is_matched_placeholder()
                || buffer_financed_ids.contains(&t.id)
            {
                continue;
            }
            let name = t
                .category_id
                .and_then(|cid| cat_names.get(&cid).cloned())
                .unwrap_or_else(|| "Uncategorized".to_owned());
            records.push((month_u32, name, t.amount));
        }
    }

    let inflation_label = if inf_dec.is_sign_negative() {
        format!("{}%", inf_dec.normalize())
    } else {
        format!("+{}%", inf_dec.normalize())
    };
    let report = compute_annual_actuals_report(year, &records, inf_dec);
    Ok(AnnualActualsDto {
        year: report.year,
        available_years,
        months_observed: report.months_observed,
        inflation_pct: inflation_label,
        categories: report
            .categories
            .into_iter()
            .map(|c| AnnualCategoryActualDto {
                category_name: c.category_name,
                active_months: c.active_months,
                ytd_actual: c.ytd_actual,
                monthly_average: c.monthly_average,
                inflation_adjusted_monthly: c.inflation_adjusted_monthly,
            })
            .collect(),
        total_ytd_actual: report.total_ytd_actual,
        total_monthly_average: report.total_monthly_average,
        total_inflation_adjusted_monthly: report.total_inflation_adjusted_monthly,
    })
}
