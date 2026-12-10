//! Server function for the read-only "Projections" section of the Retirement
//! goals card (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §7, stage 3).
//!
//! Every number is computed in code by
//! `budget_domain::retirement_projection` (no AI) and formatted here into
//! display strings, so the wire carries DTOs only (`ARCH-API-DTOS-1`). A cell
//! with no value carries the reason (the inputs it needs, or why it is
//! undefined) for the card to show, never a stand-in number.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// One table cell: the text, plus why it is blank when it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellDto {
    /// The value ("$1,234.56", "6%"), or "—".
    pub text: String,
    /// Why there is no value ("needs: Birth year, Inflation"), when there is none.
    pub note: Option<String>,
}

/// One scenario × withdrawal-rate row of the income table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomeRowDto {
    /// "Low (5%)".
    pub scenario: String,
    /// "5%".
    pub rate: CellDto,
    /// Projected balance at the age (year-Y dollars).
    pub balance: CellDto,
    /// Monthly withdrawal, year-Y dollars.
    pub nominal: CellDto,
    /// Monthly withdrawal, base-year dollars.
    pub real: CellDto,
    /// After tax, base-year dollars.
    pub after_tax: CellDto,
    /// Withdrawal (after tax when entered) plus counted other income.
    pub total: CellDto,
    /// Income if the balance were 20% lower (base-year $, after tax when entered).
    pub drop_20: CellDto,
    /// Income if the balance were 30% lower.
    pub drop_30: CellDto,
}

/// One spending target × withdrawal rate row of the target table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetRowDto {
    /// "$8,000 a month at 6%".
    pub label: String,
    /// Target balance, base-year dollars.
    pub real: CellDto,
    /// Target balance, year-Y dollars.
    pub nominal: CellDto,
    /// Per scenario (low, mid, high): the gap.
    pub gaps: Vec<CellDto>,
    /// Per scenario: the extra monthly saving needed beyond today's savings.
    pub extra: Vec<CellDto>,
    /// Per scenario: the total monthly saving needed.
    pub needed: Vec<CellDto>,
}

/// One scenario row of the bridge table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeRowDto {
    /// "Low (5%)".
    pub scenario: String,
    /// Reachable at the age.
    pub reachable: CellDto,
    /// Roth (partly reachable).
    pub partly: CellDto,
    /// Locked until a later age.
    pub locked: CellDto,
    /// Unknown access.
    pub unknown: CellDto,
    /// New savings (destination account unknown).
    pub new_savings: CellDto,
}

/// One account's access at the age.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessDto {
    /// Account label.
    pub label: String,
    /// "Reachable (taxable)", "Locked until 59.5", "Unknown access (no profile)"…
    pub access: String,
}

/// Everything at one retirement age.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgeDto {
    /// "Retire at 50: counted to January 2036 (the year you turn 50), 109 months away".
    pub heading: String,
    /// Set when this end of the range is not entered (no tables then).
    pub not_entered: Option<String>,
    /// Scenario × rate rows.
    pub income_rows: Vec<IncomeRowDto>,
    /// Target rows.
    pub target_rows: Vec<TargetRowDto>,
    /// Scenario labels, in table order.
    pub scenario_labels: Vec<String>,
    /// Bridge rows.
    pub bridge_rows: Vec<BridgeRowDto>,
    /// Account access at this age.
    pub access: Vec<AccessDto>,
}

/// One target row of the years-to-target table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YearsRowDto {
    /// "$8,000 a month at 6%".
    pub label: String,
    /// Per scenario (low, mid, high).
    pub cells: Vec<CellDto>,
}

/// The whole section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionDto {
    /// Base-year label for column headings ("2026"), or "base-year".
    pub base_year: String,
    /// Whether a tax rate is entered (after-tax columns and gross-up apply).
    pub tax_entered: bool,
    /// Lines describing the inputs used (balance, as-of day, savings, scenarios,
    /// other income, accounts left out).
    pub input_lines: Vec<String>,
    /// Each end of the retirement age range.
    pub ages: Vec<AgeDto>,
    /// Scenario labels for the years-to-target table.
    pub scenario_labels: Vec<String>,
    /// Years-to-target rows.
    pub years_rows: Vec<YearsRowDto>,
    /// Every missing input, as the owner sees it.
    pub missing: Vec<String>,
}

/// Compute the projections for the signed-in user.
///
/// # Errors
/// HTTP 401 without a session; 503 when the states are not mounted; 500 on a
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn get_retirement_projection() -> Result<ProjectionDto, ServerFnError> {
    use crate::server_state::MonthViewState;
    use crate::server_state::retirement::RetirementState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let (state, ledger) = tokio::try_join!(RetirementState::extract(), MonthViewState::extract())?;
    let report = budget_app_services::retirement_projection(
        &state.goals,
        state.snapshot_reads.as_ref(),
        budget_app_services::LedgerRepos {
            months: ledger.months.as_ref(),
            transactions: ledger.transactions.as_ref(),
            funds: ledger.funds.as_ref(),
        },
        user.id(),
        chrono::Utc::now(),
    )
    .await
    .map_err(|e| ServerFnError::ServerError {
        message: e.to_string(),
        code: 500,
        details: None,
    })?;
    Ok(super::retirement_projections_format::to_dto(&report))
}
