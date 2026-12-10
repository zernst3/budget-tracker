//! Deterministic retirement projections (`docs/PORTFOLIO_REVIEW_REDESIGN.md`
//! §7, stage 3). Pure functions over the owner's goals, the latest account
//! values and the ledger's savings: no I/O, no AI, exact `Decimal` money
//! (`BUDGET-MONEY-1`, `ARCH-EXACT-DECIMALS-1`).
//!
//! ## No figure the owner did not enter
//!
//! Every output is a [`Figure`]. When an input it needs is blank the figure is
//! [`Figure::NotEnoughData`] naming every missing input; nothing is filled in.
//! There is no 4% rule and no built-in return, inflation or tax rate. The only
//! constants are the ones the owner asked for: the 20% and 30% market-drop
//! cases and the 60-year search horizon for "years to target".
//!
//! ## Formulas (all monthly, `r` = annual nominal % ÷ 1200)
//!
//! - **Months to an age `A`:** retirement is counted to January of the year the
//!   owner turns `A` (`Y = birth_year + A`; the birth month is not entered):
//!   `n = 12·(Y − this year) − (this month − 1)`, at least 0.
//! - **Projected balance:** `FV = B·(1+r)ⁿ + S·((1+r)ⁿ − 1)/r`, with `B` the
//!   current investment balance and `S` the ledger's average monthly savings
//!   (income − spending) added at the end of each month.
//! - **Monthly income:** variable-percentage withdrawal, `FV · w / 1200` for an
//!   annual rate `w`%. In base-year dollars: divided by `(1 + i/100)^(Y − base
//!   year)`. After tax: `× (1 − t/100)`. Counted other income (Social Security,
//!   pension, partner; only when marked "count") is added as entered, read as
//!   base-year dollars and untaxed.
//! - **Target balance:** `spending × 12 / (w/100)`, grossed up `÷ (1 − t/100)`
//!   when a tax rate is entered, then `× (1 + i/100)^(Y − base year)` into
//!   year-`Y` dollars.
//! - **Gap** `= target − FV` (positive = short). **Monthly saving needed:**
//!   `(target − B·(1+r)ⁿ) / a` with `a = ((1+r)ⁿ − 1)/r`; the extra beyond
//!   today's savings is `max(gap, 0) / a`.
//! - **Years to target:** the first month `m` (from this month, up to 60
//!   years) at which `B·(1+r)^m + S·a(m)` reaches the target inflated to that
//!   month's year.
//! - **Market drop:** the same income from `0.8·FV` and `0.7·FV`. Income
//!   falls; the balance is never run down (see [`math::balance_after_withdrawals`]).
//! - **Bridge:** each account's current value grows by `(1+r)ⁿ` and is
//!   classified by [`bridge::access_at`]; the savings part of `FV`
//!   (`S·a`) goes to no known account, so it is "new savings, account unknown".

pub mod bridge;
mod compute;
pub mod figure;
pub mod math;
mod types;

use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::account_snapshot::AccountValueBasis;
use crate::money::Money;
use crate::retirement::{OtherIncome, RetirementGoals};

pub use bridge::{Access, AccountProfileState, ReachableBecause, UnknownBecause, access_at};
pub use figure::{Figure, ProjectionInput, Undefined};
pub use types::{
    AccountAccessAtAge, AgeProjection, AgeSlot, BridgeSplit, GapToTarget, IncomeAtRate,
    IncomeLevels, OtherIncomeLine, OtherIncomeSource, OtherIncomeStatus, RetirementProjection,
    ScenarioAtAge, TargetBalance, TargetReached, YearsToTarget,
};

use compute::{age_projection, years_to_target};
use figure::merge;

/// "Years to target" looks this far ahead before answering "not within".
pub const YEARS_TO_TARGET_HORIZON: u32 = 60;

/// The market-drop cases, as the share of the balance that is LOST (20%, 30%).
pub const MARKET_DROPS_PCT: [u32; 2] = [20, 30];

/// Which end of an owner-entered range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RangeEnd {
    /// The low end.
    Low,
    /// The high end.
    High,
}

/// A return scenario from the owner's nominal return range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Scenario {
    /// The low end.
    Low,
    /// Halfway between the two ends.
    Mid,
    /// The high end.
    High,
}

/// One investment account's latest value and what the owner said about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountBalance {
    /// The account label.
    pub label: String,
    /// The latest saved value.
    pub value: Money,
    /// How far the value can be trusted.
    pub basis: AccountValueBasis,
    /// The access profile.
    pub profile: AccountProfileState,
}

/// The ledger's average monthly savings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonthlySavings {
    /// Average income − average spending, a month (may be negative).
    pub amount: Money,
    /// Ledger months it averages over (at least 1).
    pub months_observed: u32,
}

/// Everything the projection reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionInputs {
    /// The goals (an empty profile when none is saved).
    pub goals: RetirementGoals,
    /// Every investment account with a saved value.
    pub accounts: Vec<AccountBalance>,
    /// The day those values were saved.
    pub balances_as_of: Option<NaiveDate>,
    /// Savings from the ledger; `None` when the ledger has no months.
    pub savings: Option<MonthlySavings>,
    /// Today (home timezone).
    pub today: NaiveDate,
}

/// The owner inputs, each resolved to a [`Figure`] once.
struct Context<'a> {
    today: NaiveDate,
    birth_year: Figure<i32>,
    returns: [(Scenario, Figure<Decimal>); 3],
    rates: [(RangeEnd, Figure<Decimal>); 2],
    spending: [(RangeEnd, Figure<Decimal>); 2],
    base_year: Figure<i32>,
    inflation: Figure<Decimal>,
    tax: Figure<Decimal>,
    balance: Figure<Decimal>,
    savings: Figure<Decimal>,
    other_income: Figure<Decimal>,
    accounts: &'a [AccountBalance],
}

const BOTH_ENDS: [RangeEnd; 2] = [RangeEnd::Low, RangeEnd::High];

/// Run every projection. Total: never panics, never invents an input.
#[must_use]
pub fn project_retirement(inputs: &ProjectionInputs) -> RetirementProjection {
    let g = &inputs.goals;
    let ctx = context(inputs);
    let ages = age_slots(g);

    let mut missing = Vec::new();
    for f in [
        ctx.birth_year.missing(),
        ctx.base_year.missing(),
        ctx.inflation.missing(),
        ctx.tax.missing(),
        ctx.balance.missing(),
        ctx.savings.missing(),
        ctx.other_income.missing(),
    ] {
        missing = merge(missing, f);
    }
    for (_, f) in &ctx.returns {
        missing = merge(missing, f.missing());
    }
    for (_, f) in ctx.rates.iter().chain(ctx.spending.iter()) {
        missing = merge(missing, f.missing());
    }
    for (_, f) in &ages {
        missing = merge(missing, f.missing());
    }

    let years_to_target = ctx
        .returns
        .iter()
        .flat_map(|(scenario, ret)| {
            target_pairs().map(|(s, w)| YearsToTarget {
                scenario: *scenario,
                spending: s,
                rate: w,
                reached: years_to_target(&ctx, ret.clone(), s, w),
            })
        })
        .collect();

    RetirementProjection {
        today: inputs.today,
        current_balance: ctx.balance.clone().map(money),
        balances_as_of: inputs.balances_as_of,
        estimated_accounts: inputs
            .accounts
            .iter()
            .filter(|a| a.basis != AccountValueBasis::Reported)
            .map(|a| a.label.clone())
            .collect(),
        monthly_savings: Figure::required(inputs.savings, ProjectionInput::MonthlySavings),
        scenarios: ctx.returns.to_vec(),
        other_income: other_income_lines(g),
        ages: ages
            .into_iter()
            .map(|(end, age)| AgeSlot {
                end,
                projection: age.map(|a| age_projection(&ctx, a)),
            })
            .collect(),
        years_to_target,
        missing,
        spending_base_year: g.spending_base_year,
        target_spending: g.target_monthly_spending,
        withdrawal_rate_pct: g.withdrawal_rate_pct,
        retirement_tax_rate_pct: g.retirement_tax_rate_pct,
    }
}

fn context(inputs: &ProjectionInputs) -> Context<'_> {
    use ProjectionInput as I;
    let g = &inputs.goals;
    let ret_low = Figure::required(g.nominal_return_pct.low, I::NominalReturnLow);
    let ret_high = Figure::required(g.nominal_return_pct.high, I::NominalReturnHigh);
    let ret_mid = ret_low
        .clone()
        .zip(ret_high.clone())
        .map(|(l, h)| (l + h) / Decimal::TWO);
    let balance = (!inputs.accounts.is_empty())
        .then(|| inputs.accounts.iter().map(|a| a.value.as_decimal()).sum());
    Context {
        today: inputs.today,
        birth_year: Figure::required(g.birth_year, I::BirthYear),
        returns: [
            (Scenario::Low, ret_low),
            (Scenario::Mid, ret_mid),
            (Scenario::High, ret_high),
        ],
        rates: [
            (
                RangeEnd::Low,
                Figure::required(g.withdrawal_rate_pct.low, I::WithdrawalRateLow),
            ),
            (
                RangeEnd::High,
                Figure::required(g.withdrawal_rate_pct.high, I::WithdrawalRateHigh),
            ),
        ],
        spending: [
            (
                RangeEnd::Low,
                Figure::required(
                    g.target_monthly_spending.low.map(|m| m.as_decimal()),
                    I::TargetSpendingLow,
                ),
            ),
            (
                RangeEnd::High,
                Figure::required(
                    g.target_monthly_spending.high.map(|m| m.as_decimal()),
                    I::TargetSpendingHigh,
                ),
            ),
        ],
        base_year: Figure::required(g.spending_base_year, I::SpendingBaseYear),
        inflation: Figure::required(g.inflation_pct, I::Inflation),
        tax: Figure::required(g.retirement_tax_rate_pct, I::RetirementTaxRate),
        balance: Figure::required(balance, I::InvestmentBalances),
        savings: Figure::required(
            inputs.savings.map(|s| s.amount.as_decimal()),
            I::MonthlySavings,
        ),
        other_income: counted_other_income(g),
        accounts: &inputs.accounts,
    }
}

/// The ends of the retirement age range to project; one slot when both ends
/// are the same age.
fn age_slots(g: &RetirementGoals) -> Vec<(RangeEnd, Figure<i32>)> {
    match (g.retirement_age.low, g.retirement_age.high) {
        (Some(l), Some(h)) if l == h => vec![(RangeEnd::Low, Figure::Value(l))],
        (low, high) => vec![
            (
                RangeEnd::Low,
                Figure::required(low, ProjectionInput::RetirementAgeLow),
            ),
            (
                RangeEnd::High,
                Figure::required(high, ProjectionInput::RetirementAgeHigh),
            ),
        ],
    }
}

fn target_pairs() -> impl Iterator<Item = (RangeEnd, RangeEnd)> {
    BOTH_ENDS
        .into_iter()
        .flat_map(|s| BOTH_ENDS.into_iter().map(move |w| (s, w)))
}

fn pick<T: Clone>(pairs: &[(RangeEnd, Figure<T>); 2], end: RangeEnd) -> Figure<T> {
    let i = usize::from(end == RangeEnd::High);
    pairs[i].1.clone()
}

fn money(d: Decimal) -> Money {
    Money::from_decimal(d).round_to_cents()
}

fn too_large<T>(v: Option<T>) -> Figure<T> {
    Figure::defined(v, Undefined::TooLarge)
}

/// `12·(Y − this year) − (this month − 1)`, at least 0.
fn months_until(today: NaiveDate, year: i32) -> u32 {
    let months = 12 * (i64::from(year) - i64::from(today.year())) - i64::from(today.month0());
    u32::try_from(months.max(0)).unwrap_or(u32::MAX)
}

fn other_income_lines(g: &RetirementGoals) -> Vec<OtherIncomeLine> {
    [
        (OtherIncomeSource::SocialSecurity, g.social_security),
        (OtherIncomeSource::Pension, g.pension),
        (OtherIncomeSource::Partner, g.partner_income),
    ]
    .into_iter()
    .map(|(source, income)| OtherIncomeLine {
        source,
        status: other_income_status(income),
    })
    .collect()
}

fn other_income_status(income: OtherIncome) -> OtherIncomeStatus {
    match (income.include, income.monthly) {
        (Some(true), Some(m)) => OtherIncomeStatus::Counted(m),
        (Some(true), None) => OtherIncomeStatus::MissingAmount,
        (Some(false), _) => OtherIncomeStatus::NotCounted,
        (None, _) => OtherIncomeStatus::NotDecided,
    }
}

/// The sum of the sources marked "count"; `NotEnoughData` naming each one
/// marked "count" without an amount. Zero when none is marked "count".
fn counted_other_income(g: &RetirementGoals) -> Figure<Decimal> {
    let mut total = Figure::Value(Decimal::ZERO);
    for (income, input) in [
        (g.social_security, ProjectionInput::SocialSecurityMonthly),
        (g.pension, ProjectionInput::PensionMonthly),
        (g.partner_income, ProjectionInput::PartnerIncomeMonthly),
    ] {
        if income.include == Some(true) {
            let amount = Figure::required(income.monthly.map(|m| m.as_decimal()), input);
            total = total.zip(amount).map(|(t, a)| t + a);
        }
    }
    total
}

#[cfg(test)]
mod tests;
