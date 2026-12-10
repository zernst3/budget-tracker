//! [`Figure`]: a computed number, or the reason there is none.
//!
//! Every projection output is a `Figure`. A figure whose inputs were not all
//! entered is [`Figure::NotEnoughData`] naming them; it is never filled with a
//! value the owner did not enter. Combining figures ([`Figure::zip`]) merges
//! their missing-input lists, so a figure always names EVERY input it lacks,
//! not just the first.

use serde::{Deserialize, Serialize};

/// An owner input that some projection figure needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ProjectionInput {
    /// `birth_year`.
    BirthYear,
    /// The low end of the retirement age range.
    RetirementAgeLow,
    /// The high end of the retirement age range.
    RetirementAgeHigh,
    /// The low end of the nominal return range.
    NominalReturnLow,
    /// The high end of the nominal return range.
    NominalReturnHigh,
    /// The low end of the withdrawal rate range.
    WithdrawalRateLow,
    /// The high end of the withdrawal rate range.
    WithdrawalRateHigh,
    /// The low end of the net monthly spending target.
    TargetSpendingLow,
    /// The high end of the net monthly spending target.
    TargetSpendingHigh,
    /// The year whose dollars the spending target is in.
    SpendingBaseYear,
    /// Inflation, % a year.
    Inflation,
    /// Tax rate in retirement.
    RetirementTaxRate,
    /// At least one investment account value (from the daily snapshots).
    InvestmentBalances,
    /// Average monthly savings (needs at least one ledger month).
    MonthlySavings,
    /// Social Security's monthly amount (it is marked to be counted).
    SocialSecurityMonthly,
    /// The pension's monthly amount (it is marked to be counted).
    PensionMonthly,
    /// The partner's monthly income (it is marked to be counted).
    PartnerIncomeMonthly,
}

impl ProjectionInput {
    /// A stable code (matches the goals form's field names where one exists).
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::BirthYear => "birth_year",
            Self::RetirementAgeLow => "retirement_age_low",
            Self::RetirementAgeHigh => "retirement_age_high",
            Self::NominalReturnLow => "nominal_return_low_pct",
            Self::NominalReturnHigh => "nominal_return_high_pct",
            Self::WithdrawalRateLow => "withdrawal_rate_low_pct",
            Self::WithdrawalRateHigh => "withdrawal_rate_high_pct",
            Self::TargetSpendingLow => "target_monthly_spending_low",
            Self::TargetSpendingHigh => "target_monthly_spending_high",
            Self::SpendingBaseYear => "spending_base_year",
            Self::Inflation => "inflation_pct",
            Self::RetirementTaxRate => "retirement_tax_rate_pct",
            Self::InvestmentBalances => "investment_balances",
            Self::MonthlySavings => "monthly_savings",
            Self::SocialSecurityMonthly => "social_security_monthly",
            Self::PensionMonthly => "pension_monthly",
            Self::PartnerIncomeMonthly => "partner_income_monthly",
        }
    }

    /// What the owner sees in the missing-data list.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BirthYear => "Birth year",
            Self::RetirementAgeLow => "Retire at age (low)",
            Self::RetirementAgeHigh => "Retire at age (high)",
            Self::NominalReturnLow => "Nominal return, low",
            Self::NominalReturnHigh => "Nominal return, high",
            Self::WithdrawalRateLow => "Withdrawal, low",
            Self::WithdrawalRateHigh => "Withdrawal, high",
            Self::TargetSpendingLow => "Net monthly spending, low",
            Self::TargetSpendingHigh => "Net monthly spending, high",
            Self::SpendingBaseYear => "In dollars of year",
            Self::Inflation => "Inflation",
            Self::RetirementTaxRate => "Tax rate in retirement",
            Self::InvestmentBalances => {
                "Investment account values (open the portfolio page to save today's)"
            }
            Self::MonthlySavings => "Monthly savings (needs at least one ledger month)",
            Self::SocialSecurityMonthly => "Social Security ($ a month)",
            Self::PensionMonthly => "Pension ($ a month)",
            Self::PartnerIncomeMonthly => "Partner income ($ a month)",
        }
    }
}

/// Why a figure that has all its inputs still has no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Undefined {
    /// The number does not fit in a `Decimal` (an extreme return or horizon).
    TooLarge,
    /// A 0% withdrawal rate needs an infinite balance.
    ZeroWithdrawalRate,
    /// A 100% tax rate cannot be grossed up.
    FullTaxRate,
    /// There are no months left before this age to save in.
    NoMonthsLeft,
}

impl Undefined {
    /// What the owner sees.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TooLarge => "too large to compute",
            Self::ZeroWithdrawalRate => "undefined at a 0% withdrawal rate",
            Self::FullTaxRate => "undefined at a 100% tax rate",
            Self::NoMonthsLeft => "no months left before this age",
        }
    }
}

/// A computed value, or why there is none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Figure<T> {
    /// The value.
    Value(T),
    /// Inputs the owner has not entered (sorted, no duplicates).
    NotEnoughData {
        /// The missing inputs.
        missing: Vec<ProjectionInput>,
    },
    /// All inputs are present but the value does not exist.
    Undefined(Undefined),
}

impl<T> Figure<T> {
    /// `Value(v)` when `v` is `Some`, else `NotEnoughData { missing: [input] }`.
    #[must_use]
    pub fn required(v: Option<T>, input: ProjectionInput) -> Self {
        v.map_or_else(
            || Self::NotEnoughData {
                missing: vec![input],
            },
            Self::Value,
        )
    }

    /// `Value(v)` when `v` is `Some`, else `Undefined(why)`.
    #[must_use]
    pub fn defined(v: Option<T>, why: Undefined) -> Self {
        v.map_or(Self::Undefined(why), Self::Value)
    }

    /// The value, if there is one.
    #[must_use]
    pub const fn value(&self) -> Option<&T> {
        match self {
            Self::Value(v) => Some(v),
            _ => None,
        }
    }

    /// The missing inputs (empty for a value or an undefined figure).
    #[must_use]
    pub fn missing(&self) -> &[ProjectionInput] {
        match self {
            Self::NotEnoughData { missing } => missing,
            _ => &[],
        }
    }

    /// Borrow the value.
    #[must_use]
    pub fn as_ref(&self) -> Figure<&T> {
        match self {
            Self::Value(v) => Figure::Value(v),
            Self::NotEnoughData { missing } => Figure::NotEnoughData {
                missing: missing.clone(),
            },
            Self::Undefined(u) => Figure::Undefined(*u),
        }
    }

    /// Map the value.
    #[must_use]
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Figure<U> {
        self.and_then(|v| Figure::Value(f(v)))
    }

    /// Chain a computation that can itself be missing or undefined.
    #[must_use]
    pub fn and_then<U>(self, f: impl FnOnce(T) -> Figure<U>) -> Figure<U> {
        match self {
            Self::Value(v) => f(v),
            Self::NotEnoughData { missing } => Figure::NotEnoughData { missing },
            Self::Undefined(u) => Figure::Undefined(u),
        }
    }

    /// Both values, or every input either side is missing (merged). Missing
    /// data outranks an undefined value: the owner can fix the former.
    #[must_use]
    pub fn zip<U>(self, other: Figure<U>) -> Figure<(T, U)> {
        match (self, other) {
            (Self::Value(a), Figure::Value(b)) => Figure::Value((a, b)),
            (Self::NotEnoughData { missing: a }, Figure::NotEnoughData { missing: b }) => {
                Figure::NotEnoughData {
                    missing: merge(a, &b),
                }
            }
            (Self::NotEnoughData { missing }, _) | (_, Figure::NotEnoughData { missing }) => {
                Figure::NotEnoughData { missing }
            }
            (Self::Undefined(u), _) | (_, Figure::Undefined(u)) => Figure::Undefined(u),
        }
    }
}

/// `a ∪ b`, sorted, without duplicates.
#[must_use]
pub fn merge(mut a: Vec<ProjectionInput>, b: &[ProjectionInput]) -> Vec<ProjectionInput> {
    a.extend_from_slice(b);
    a.sort_unstable();
    a.dedup();
    a
}
