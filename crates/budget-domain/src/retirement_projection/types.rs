//! The projection's output types (see the parent module for the formulas).

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::bridge::Access;
use super::figure::{Figure, ProjectionInput};
use super::{MonthlySavings, RangeEnd, Scenario};
use crate::money::Money;
use crate::retirement::{InvestmentAccountKind, OptionalRange};

/// Monthly income from the balance at one withdrawal rate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomeLevels {
    /// Before tax, in year-`Y` dollars.
    pub gross_nominal: Figure<Money>,
    /// Before tax, in base-year dollars.
    pub gross_real: Figure<Money>,
    /// After tax, in base-year dollars.
    pub net_real: Figure<Money>,
}

/// Income at one withdrawal rate, from the projected balance and after drops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomeAtRate {
    /// Which end of the withdrawal range.
    pub rate: RangeEnd,
    /// The annual rate, %.
    pub annual_rate_pct: Figure<Decimal>,
    /// From the projected balance.
    pub at_balance: IncomeLevels,
    /// From the balance after each [`MARKET_DROPS_PCT`] drop, in that order.
    pub after_drops: Vec<IncomeLevels>,
    /// Withdrawal income (after tax when a tax rate is entered) plus counted
    /// other income, base-year dollars.
    pub total_real: Figure<Money>,
    /// Whether `total_real` is after tax (a tax rate was entered).
    pub after_tax: bool,
}

/// The balance needed at one spending target and withdrawal rate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetBalance {
    /// Which end of the spending target.
    pub spending: RangeEnd,
    /// Which end of the withdrawal range.
    pub rate: RangeEnd,
    /// In base-year dollars.
    pub real: Figure<Money>,
    /// In year-`Y` dollars.
    pub nominal: Figure<Money>,
    /// Whether it is grossed up for tax (a tax rate was entered).
    pub grossed_up_for_tax: bool,
}

/// How far one scenario's projected balance is from one target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GapToTarget {
    /// Which end of the spending target.
    pub spending: RangeEnd,
    /// Which end of the withdrawal range.
    pub rate: RangeEnd,
    /// Target − projected balance (positive = short), year-`Y` dollars.
    pub gap: Figure<Money>,
    /// Total monthly saving that reaches the target by the age (0 when the
    /// balance alone gets there).
    pub monthly_saving_needed: Figure<Money>,
    /// The part of that beyond today's average savings (0 when on track).
    pub extra_monthly_saving: Figure<Money>,
}

/// One scenario's projected balance split by access at the age.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeSplit {
    /// Each account's current value grown to the age, in `accounts` order.
    pub per_account: Vec<Money>,
    /// Sum of reachable accounts.
    pub reachable: Money,
    /// Sum of Roth accounts (partly reachable; split unknown).
    pub partly: Money,
    /// Sum of locked accounts.
    pub locked: Money,
    /// Sum of accounts whose access is unknown.
    pub unknown: Money,
    /// Future savings, whose destination account is not known.
    pub new_savings: Money,
}

/// One scenario at one age.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioAtAge {
    /// The scenario.
    pub scenario: Scenario,
    /// Its annual nominal return, %.
    pub annual_return_pct: Figure<Decimal>,
    /// The projected balance at the age, year-`Y` dollars.
    pub balance: Figure<Money>,
    /// Income at each withdrawal rate.
    pub incomes: Vec<IncomeAtRate>,
    /// Gap to each target, in [`AgeProjection::targets`] order.
    pub gaps: Vec<GapToTarget>,
    /// The bridge split.
    pub bridge: Figure<BridgeSplit>,
}

/// One account's access at one age.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountAccessAtAge {
    /// The account label.
    pub label: String,
    /// Its kind, when the profile has one.
    pub kind: Option<InvestmentAccountKind>,
    /// Access at the age.
    pub access: Access,
}

/// Everything at one retirement age.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgeProjection {
    /// The age.
    pub age: i32,
    /// The year the owner turns it (`birth_year + age`).
    pub retirement_year: Figure<i32>,
    /// Months from this month to January of that year (0 if already there).
    pub months_until: Figure<u32>,
    /// The targets (scenario-independent).
    pub targets: Vec<TargetBalance>,
    /// Each scenario.
    pub scenarios: Vec<ScenarioAtAge>,
    /// Each account's access at this age, in input order.
    pub access: Vec<AccountAccessAtAge>,
}

/// One end of the retirement age range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgeSlot {
    /// Which end.
    pub end: RangeEnd,
    /// The projection, or the missing age.
    pub projection: Figure<AgeProjection>,
}

/// When a target is first reached at today's savings rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetReached {
    /// Months from this month.
    pub months: u32,
    /// The calendar year.
    pub year: i32,
    /// The calendar month, 1–12.
    pub month: u32,
    /// The owner's age that year (`year − birth_year`), when the birth year
    /// is entered.
    pub age: Option<i32>,
}

/// Years to one target in one scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YearsToTarget {
    /// The scenario.
    pub scenario: Scenario,
    /// Which end of the spending target.
    pub spending: RangeEnd,
    /// Which end of the withdrawal range.
    pub rate: RangeEnd,
    /// `Some` when reached within [`YEARS_TO_TARGET_HORIZON`], `None` when not.
    pub reached: Figure<Option<TargetReached>>,
}

/// One other income source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OtherIncomeSource {
    /// Social Security.
    SocialSecurity,
    /// A pension.
    Pension,
    /// A partner's income.
    Partner,
}

impl OtherIncomeSource {
    /// What the owner reads.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SocialSecurity => "Social Security",
            Self::Pension => "Pension",
            Self::Partner => "Partner income",
        }
    }
}

/// Whether an other-income source is counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OtherIncomeStatus {
    /// Marked "count", with this monthly amount.
    Counted(Money),
    /// Marked "count" but no amount entered.
    MissingAmount,
    /// Marked "do not count".
    NotCounted,
    /// Not decided.
    NotDecided,
}

/// One other-income line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherIncomeLine {
    /// The source.
    pub source: OtherIncomeSource,
    /// Its status.
    pub status: OtherIncomeStatus,
}

/// The whole projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetirementProjection {
    /// Today (home timezone).
    pub today: NaiveDate,
    /// Sum of the latest account values.
    pub current_balance: Figure<Money>,
    /// The day those values were saved.
    pub balances_as_of: Option<NaiveDate>,
    /// Labels whose value is estimated or partial.
    pub estimated_accounts: Vec<String>,
    /// Average monthly savings used.
    pub monthly_savings: Figure<MonthlySavings>,
    /// The three return scenarios.
    pub scenarios: Vec<(Scenario, Figure<Decimal>)>,
    /// Other income sources.
    pub other_income: Vec<OtherIncomeLine>,
    /// Each end of the retirement age range.
    pub ages: Vec<AgeSlot>,
    /// Years to each target in each scenario (age-independent).
    pub years_to_target: Vec<YearsToTarget>,
    /// Every input some figure lacks, sorted.
    pub missing: Vec<ProjectionInput>,
    /// Echo of the owner's base year, for labels.
    pub spending_base_year: Option<i32>,
    /// Echo of the owner's spending targets, for labels.
    pub target_spending: OptionalRange<Money>,
    /// Echo of the owner's withdrawal range, for labels.
    pub withdrawal_rate_pct: OptionalRange<Decimal>,
    /// Echo of the owner's tax rate.
    pub retirement_tax_rate_pct: Option<Decimal>,
}

impl RetirementProjection {
    /// The spending target at one end, as entered.
    #[must_use]
    pub const fn spending_target(&self, end: RangeEnd) -> Option<Money> {
        match end {
            RangeEnd::Low => self.target_spending.low,
            RangeEnd::High => self.target_spending.high,
        }
    }

    /// The withdrawal rate at one end, as entered.
    #[must_use]
    pub const fn withdrawal_rate(&self, end: RangeEnd) -> Option<Decimal> {
        match end {
            RangeEnd::Low => self.withdrawal_rate_pct.low,
            RangeEnd::High => self.withdrawal_rate_pct.high,
        }
    }
}
