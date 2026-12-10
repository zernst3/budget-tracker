//! Retirement projections (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §7, stage 3):
//! gather the inputs and hand them to the pure
//! [`budget_domain::retirement_projection::project_retirement`], where every
//! formula and every "not enough data" rule lives.
//!
//! ## Inputs
//!
//! - the goals profile (an empty one before the first save: every figure is
//!   then "not enough data", never a default);
//! - the investment accounts and their profiles
//!   ([`RetirementGoalsService::investment_accounts`]);
//! - the latest daily account values ([`AccountSnapshotRepository::latest_day`]).
//!   Only labels that are investment accounts count: a cash label such as the
//!   reserved buffer is listed as left out, never projected
//!   (`BUDGET-BUFFER-UNTRACKED-1`, `BUDGET-CASH-1`);
//! - average monthly savings = the ledger's trailing average income − average
//!   spending ([`trailing_ledger_cash_flow`]).
//!
//! The four reads are independent and run together
//! (`ARCH-PARALLEL-INDEPENDENT-1`); each is a fixed number of queries
//! (`SQL-DB-NPLUSONE-1`). Async throughout (`RUST-DOMAIN-5`).

use chrono::{DateTime, NaiveDate, Utc};

use budget_domain::account_snapshot::{AccountSnapshotRepository, AccountValueSnapshot};
use budget_domain::ids::UserId;
use budget_domain::repositories::{FundRepository, MonthRepository, TransactionRepository};
use budget_domain::retirement::RetirementGoals;
use budget_domain::retirement_projection::{
    AccountBalance, AccountProfileState, MonthlySavings, ProjectionInputs, RetirementProjection,
    project_retirement,
};
use budget_domain::trailing_cash_flow::LedgerCashFlow;

use crate::account_snapshots::home_date;
use crate::error::ServiceError;
use crate::ledger_cash_flow::trailing_ledger_cash_flow;
use crate::retirement::{InvestmentAccountRow, RetirementGoalsService};

/// The ledger repositories the savings figure reads.
pub struct LedgerRepos<'a> {
    /// Months.
    pub months: &'a dyn MonthRepository,
    /// Transactions.
    pub transactions: &'a dyn TransactionRepository,
    /// Funds (for the buffer-financed rows the cash flow leaves out).
    pub funds: &'a dyn FundRepository,
}

/// The projection plus what was left out of its balance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetirementProjectionReport {
    /// The projection.
    pub projection: RetirementProjection,
    /// Labels with a saved value that are not investment accounts (cash,
    /// the reserved buffer): not projected.
    pub not_investment_accounts: Vec<String>,
    /// Investment accounts with no value on the latest snapshot day.
    pub accounts_without_value: Vec<String>,
    /// The ledger's trailing cash flow the savings figure came from (`None`
    /// from [`build_report`], which is given only the savings). The AI review
    /// reads it for income, spending and buffer coverage (stage 4).
    pub cash_flow: Option<LedgerCashFlow>,
}

/// Gather the inputs for `user_id` and run the projection.
///
/// # Errors
/// [`ServiceError`] on a persistence failure.
pub async fn retirement_projection(
    goals: &RetirementGoalsService,
    snapshots: &dyn AccountSnapshotRepository,
    ledger: LedgerRepos<'_>,
    user_id: UserId,
    now: DateTime<Utc>,
) -> Result<RetirementProjectionReport, ServiceError> {
    // Independent reads (ARCH-PARALLEL-INDEPENDENT-1).
    let (saved_goals, rows, latest, cash_flow) = futures::try_join!(
        goals.goals(user_id),
        goals.investment_accounts(user_id),
        async { Ok::<_, ServiceError>(snapshots.latest_day(user_id).await?) },
        trailing_ledger_cash_flow(
            ledger.months,
            ledger.transactions,
            ledger.funds,
            user_id,
            now,
        ),
    )?;

    let savings = match (cash_flow.avg_monthly_income, cash_flow.avg_monthly_spending) {
        (Some(income), Some(spending)) if cash_flow.months_observed > 0 => Some(MonthlySavings {
            amount: income - spending,
            months_observed: cash_flow.months_observed,
        }),
        _ => None,
    };
    let goals = saved_goals.unwrap_or_else(|| RetirementGoals::empty(user_id, now));
    let mut report = build_report(goals, &rows, &latest, savings, home_date(now));
    report.cash_flow = Some(cash_flow);
    Ok(report)
}

/// Pure: join the latest values to the investment accounts and project.
#[must_use]
pub fn build_report(
    goals: RetirementGoals,
    rows: &[InvestmentAccountRow],
    latest: &[AccountValueSnapshot],
    savings: Option<MonthlySavings>,
    today: NaiveDate,
) -> RetirementProjectionReport {
    let mut accounts = Vec::new();
    let mut not_investment_accounts = Vec::new();
    let mut valued = vec![false; rows.len()];
    for snap in latest {
        match row_for(rows, snap) {
            Some(i) => {
                if let Some(seen) = valued.get_mut(i) {
                    *seen = true;
                }
                if let Some(row) = rows.get(i) {
                    accounts.push(AccountBalance {
                        label: snap.account_label.clone(),
                        value: snap.value,
                        basis: snap.value_basis,
                        profile: profile_state(row),
                    });
                }
            }
            None => not_investment_accounts.push(snap.account_label.clone()),
        }
    }
    let accounts_without_value = rows
        .iter()
        .zip(&valued)
        .filter(|(_, seen)| !**seen)
        .map(|(r, _)| r.label.clone())
        .collect();

    let inputs = ProjectionInputs {
        goals,
        balances_as_of: latest.iter().map(|s| s.snapshot_date).max(),
        accounts,
        savings,
        today,
    };
    RetirementProjectionReport {
        projection: project_retirement(&inputs),
        not_investment_accounts,
        accounts_without_value,
        cash_flow: None,
    }
}

/// The investment row a snapshot belongs to: same label (trimmed), else the
/// same `accounts` row.
fn row_for(rows: &[InvestmentAccountRow], snap: &AccountValueSnapshot) -> Option<usize> {
    let label = snap.account_label.trim();
    rows.iter().position(|r| r.label == label).or_else(|| {
        let id = snap.account_id?;
        rows.iter()
            .position(|r| r.account.as_ref().is_some_and(|a| a.id == id))
    })
}

fn profile_state(row: &InvestmentAccountRow) -> AccountProfileState {
    match (&row.account, &row.profile) {
        (None, _) => AccountProfileState::NoAccountRecord,
        (Some(_), None) => AccountProfileState::NoProfile,
        (Some(_), Some(p)) => AccountProfileState::Profile {
            kind: p.kind,
            access_age: p.access_age,
            rule_of_55_eligible: p.rule_of_55_eligible,
        },
    }
}

#[cfg(test)]
mod tests;
