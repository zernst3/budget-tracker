//! Retirement goals and investment account profiles: the owner-supplied inputs
//! of the goals-based portfolio review (`docs/PORTFOLIO_REVIEW_REDESIGN.md`
//! §1 and §3, stage 1).
//!
//! Everything here is OPTIONAL. The owner does not know several of these
//! figures, and the review must answer "not enough data" rather than fill a
//! gap with an assumption (`NO_FABRICATION_RULE`). So every field is an
//! `Option`, and nothing in this module supplies a default value on the
//! owner's behalf: the 2026 base year and the 59.5 access age are only what
//! the form shows pre-filled.
//!
//! ## Withdrawal strategy
//!
//! The owner's plan is a VARIABLE-PERCENTAGE withdrawal: each year, 5–6% of
//! whatever the balance is at that time (about 0.42–0.5% a month). Income
//! floats with the market and the portfolio is never over-drawn. It is not a
//! fixed-dollar "4% rule". [`RetirementGoals::withdrawal_rate_pct`] holds the
//! ANNUAL range; [`monthly_rate_pct`] derives the monthly equivalent for
//! display.
//!
//! ## Validation
//!
//! The form posts strings; the server parses them with the `parse_optional_*`
//! helpers below and checks the result with [`RetirementGoals::validate`] /
//! [`InvestmentAccountProfile::validate`] before saving
//! (`ARCH-BOUNDARY-VALIDATION-1`). The UI shows these errors as they are and
//! never re-implements a rule (`RUST-DIOXUS-13`).

use std::str::FromStr;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::error::{RepositoryError, ValidationError};
use crate::ids::{AccountId, InvestmentAccountProfileId, UserId};
use crate::money::Money;

/// The access age the profile form shows pre-filled: 59½, when a traditional
/// 401(k) or IRA can be drawn without the early-withdrawal penalty. A form
/// default only; nothing stores it unless the owner saves it.
pub const DEFAULT_ACCESS_AGE: Decimal = Decimal::from_parts(595, 0, 0, false, 1);

/// The base year the spending form shows pre-filled ("2026 dollars").
pub const DEFAULT_SPENDING_BASE_YEAR: i32 = 2026;

/// Longest free-text field (standing rules) the goals form accepts.
pub const MAX_LONG_TEXT: usize = 4000;

/// Longest short free-text field (employer match, target allocation, notes).
pub const MAX_SHORT_TEXT: usize = 1000;

/// An optional `low..=high` pair. Either end may be missing; when both are
/// present, `low <= high` ([`OptionalRange::check_order`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionalRange<T> {
    /// The low end, if known.
    pub low: Option<T>,
    /// The high end, if known.
    pub high: Option<T>,
}

// Not derived: the derive would demand `T: Default`, and an empty range needs
// no default `T` (`Money` deliberately has none).
impl<T> Default for OptionalRange<T> {
    fn default() -> Self {
        Self {
            low: None,
            high: None,
        }
    }
}

impl<T: PartialOrd + Copy> OptionalRange<T> {
    /// A range from its two optional ends (unchecked; see [`Self::check_order`]).
    #[must_use]
    pub const fn new(low: Option<T>, high: Option<T>) -> Self {
        Self { low, high }
    }

    /// Whether neither end is set.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.low.is_none() && self.high.is_none()
    }

    /// Fail when both ends are set and `low > high`.
    ///
    /// # Errors
    /// [`ValidationError::Format`] naming `field`.
    pub fn check_order(&self, field: &'static str) -> Result<(), ValidationError> {
        match (self.low, self.high) {
            (Some(low), Some(high)) if low > high => Err(ValidationError::Format {
                field,
                reason: "the low end is above the high end".to_owned(),
            }),
            _ => Ok(()),
        }
    }

    /// Map both ends through `f`.
    #[must_use]
    pub fn map<U, F: Fn(T) -> U>(self, f: F) -> OptionalRange<U> {
        OptionalRange {
            low: self.low.map(&f),
            high: self.high.map(&f),
        }
    }
}

/// An extra income source in retirement (Social Security, a pension, a
/// partner's income): whether to count it, and how much a month.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OtherIncome {
    /// `Some(true)` count it, `Some(false)` do not, `None` not decided.
    pub include: Option<bool>,
    /// Expected monthly amount, if known.
    pub monthly: Option<Money>,
}

/// The employer 401(k) match: free text, or a match % plus a cap.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EmployerMatch {
    /// Free-text description ("100% of the first 6%, vests after 3 years").
    pub text: Option<String>,
    /// The match rate, as a percent of what the owner contributes.
    pub match_pct: Option<Decimal>,
    /// The cap, as a percent of pay.
    pub cap_pct: Option<Decimal>,
}

/// The owner's retirement goals profile (`retirement_goals`, m0022). One per
/// user; every figure optional.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetirementGoals {
    /// Owner (the row key).
    pub user_id: UserId,
    /// Birth year.
    pub birth_year: Option<i32>,
    /// Target retirement age range, in whole years.
    pub retirement_age: OptionalRange<i32>,
    /// Target NET monthly spending in retirement, in dollars of
    /// [`Self::spending_base_year`].
    pub target_monthly_spending: OptionalRange<Money>,
    /// The year whose dollars the spending target is stated in.
    pub spending_base_year: Option<i32>,
    /// Assumed annual inflation, percent.
    pub inflation_pct: Option<Decimal>,
    /// Assumed annual NOMINAL return range, percent.
    pub nominal_return_pct: OptionalRange<Decimal>,
    /// ANNUAL variable-percentage withdrawal range, percent of the balance at
    /// the time (see the module docs). Monthly: [`monthly_rate_pct`].
    pub withdrawal_rate_pct: OptionalRange<Decimal>,
    /// Expected average tax rate in retirement, percent.
    pub retirement_tax_rate_pct: Option<Decimal>,
    /// The employer 401(k) match.
    pub employer_match: EmployerMatch,
    /// Social Security.
    pub social_security: OtherIncome,
    /// A pension.
    pub pension: OtherIncome,
    /// A partner's income.
    pub partner_income: OtherIncome,
    /// Target allocation, free text for now ("90% stocks / 10% bonds").
    pub target_allocation: Option<String>,
    /// Standing rules the review must never contradict, free text.
    pub standing_rules: Option<String>,
    /// Row-create instant (`ARCH-UTC-TIMESTAMPS-1`).
    pub created_at: DateTime<Utc>,
    /// Row-update instant (`ARCH-UTC-TIMESTAMPS-1`).
    pub updated_at: DateTime<Utc>,
}

/// Inclusive bounds for one percent field: `(field, min, max)`.
type PercentBounds = (&'static str, i64, i64);

const INFLATION_BOUNDS: PercentBounds = ("inflation_pct", -20, 50);
const RETURN_BOUNDS: PercentBounds = ("nominal_return_pct", -50, 50);
const WITHDRAWAL_BOUNDS: PercentBounds = ("withdrawal_rate_pct", 0, 100);
const TAX_BOUNDS: PercentBounds = ("retirement_tax_rate_pct", 0, 100);
const MATCH_BOUNDS: PercentBounds = ("employer_match_pct", 0, 1000);
const MATCH_CAP_BOUNDS: PercentBounds = ("employer_match_cap_pct", 0, 100);

impl RetirementGoals {
    /// A profile with nothing filled in, created `now`.
    #[must_use]
    pub fn empty(user_id: UserId, now: DateTime<Utc>) -> Self {
        Self {
            user_id,
            birth_year: None,
            retirement_age: OptionalRange::default(),
            target_monthly_spending: OptionalRange::default(),
            spending_base_year: None,
            inflation_pct: None,
            nominal_return_pct: OptionalRange::default(),
            withdrawal_rate_pct: OptionalRange::default(),
            retirement_tax_rate_pct: None,
            employer_match: EmployerMatch::default(),
            social_security: OtherIncome::default(),
            pension: OtherIncome::default(),
            partner_income: OtherIncome::default(),
            target_allocation: None,
            standing_rules: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// Check every set field against its bounds and every range's order.
    ///
    /// # Errors
    /// The first [`ValidationError`] found, naming the field.
    pub fn validate(&self) -> Result<(), ValidationError> {
        check_year("birth_year", self.birth_year)?;
        check_year("spending_base_year", self.spending_base_year)?;
        for age in [self.retirement_age.low, self.retirement_age.high]
            .into_iter()
            .flatten()
        {
            check_int_range("retirement_age", age, 18, 100)?;
        }
        self.retirement_age.check_order("retirement_age")?;

        for m in [
            self.target_monthly_spending.low,
            self.target_monthly_spending.high,
        ]
        .into_iter()
        .flatten()
        {
            check_non_negative("target_monthly_spending", m)?;
        }
        self.target_monthly_spending
            .check_order("target_monthly_spending")?;

        check_percent(INFLATION_BOUNDS, self.inflation_pct)?;
        check_percent(RETURN_BOUNDS, self.nominal_return_pct.low)?;
        check_percent(RETURN_BOUNDS, self.nominal_return_pct.high)?;
        self.nominal_return_pct.check_order("nominal_return_pct")?;
        check_percent(WITHDRAWAL_BOUNDS, self.withdrawal_rate_pct.low)?;
        check_percent(WITHDRAWAL_BOUNDS, self.withdrawal_rate_pct.high)?;
        self.withdrawal_rate_pct
            .check_order("withdrawal_rate_pct")?;
        check_percent(TAX_BOUNDS, self.retirement_tax_rate_pct)?;
        check_percent(MATCH_BOUNDS, self.employer_match.match_pct)?;
        check_percent(MATCH_CAP_BOUNDS, self.employer_match.cap_pct)?;

        for (field, income) in [
            ("social_security_monthly", self.social_security),
            ("pension_monthly", self.pension),
            ("partner_income_monthly", self.partner_income),
        ] {
            if let Some(m) = income.monthly {
                check_non_negative(field, m)?;
            }
        }

        check_text(
            "employer_match_text",
            self.employer_match.text.as_deref(),
            MAX_SHORT_TEXT,
        )?;
        check_text(
            "target_allocation",
            self.target_allocation.as_deref(),
            MAX_SHORT_TEXT,
        )?;
        check_text(
            "standing_rules",
            self.standing_rules.as_deref(),
            MAX_LONG_TEXT,
        )?;
        Ok(())
    }

    /// The withdrawal range as a MONTHLY percent of the balance (annual / 12),
    /// e.g. 5–6% a year → about 0.4167–0.5% a month.
    #[must_use]
    pub fn monthly_withdrawal_pct(&self) -> OptionalRange<Decimal> {
        self.withdrawal_rate_pct.map(monthly_rate_pct)
    }
}

/// The monthly equivalent of an annual percent-of-balance rate: `annual / 12`.
/// A variable-percentage withdrawal takes a share of the balance each month,
/// so the monthly share is simply a twelfth of the annual one.
#[must_use]
pub fn monthly_rate_pct(annual_pct: Decimal) -> Decimal {
    annual_pct / Decimal::from(12)
}

/// What an investment account is, for retirement purposes (m0023).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InvestmentAccountKind {
    /// Taxable brokerage: usable at any age.
    Taxable,
    /// Traditional (pre-tax) 401(k).
    Traditional401k,
    /// Traditional IRA.
    TraditionalIra,
    /// Roth 401(k).
    Roth401k,
    /// Roth IRA.
    RothIra,
    /// Health savings account.
    Hsa,
    /// Anything else.
    Other,
}

impl InvestmentAccountKind {
    /// Every kind, in form order.
    pub const ALL: [Self; 7] = [
        Self::Taxable,
        Self::Traditional401k,
        Self::TraditionalIra,
        Self::Roth401k,
        Self::RothIra,
        Self::Hsa,
        Self::Other,
    ];

    /// The stable code used on the wire and in the database enum.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Taxable => "taxable",
            Self::Traditional401k => "traditional_401k",
            Self::TraditionalIra => "traditional_ira",
            Self::Roth401k => "roth_401k",
            Self::RothIra => "roth_ira",
            Self::Hsa => "hsa",
            Self::Other => "other",
        }
    }

    /// The label the form shows.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Taxable => "Taxable brokerage",
            Self::Traditional401k => "Traditional 401(k)",
            Self::TraditionalIra => "Traditional IRA",
            Self::Roth401k => "Roth 401(k)",
            Self::RothIra => "Roth IRA",
            Self::Hsa => "HSA",
            Self::Other => "Other",
        }
    }

    /// Parse a [`Self::code`]; a blank string is "not set".
    ///
    /// # Errors
    /// [`ValidationError::Format`] for an unknown code.
    pub fn parse_optional(raw: &str) -> Result<Option<Self>, ValidationError> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        Self::ALL
            .into_iter()
            .find(|k| k.code() == raw)
            .map(Some)
            .ok_or_else(|| ValidationError::Format {
                field: "kind",
                reason: format!("unknown account kind '{raw}'"),
            })
    }
}

/// One investment account's retirement profile (`investment_account_profiles`,
/// m0023), tied to an `accounts` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvestmentAccountProfile {
    /// Stable identity.
    pub id: InvestmentAccountProfileId,
    /// Owner.
    pub user_id: UserId,
    /// The account (a real FK; one profile per account).
    pub account_id: AccountId,
    /// The account's kind, if set.
    pub kind: Option<InvestmentAccountKind>,
    /// Age its money becomes usable without penalty (59.5 = 59½), if set.
    pub access_age: Option<Decimal>,
    /// Whether the rule of 55 applies, if known.
    pub rule_of_55_eligible: Option<bool>,
    /// Free-text notes.
    pub notes: Option<String>,
    /// Row-create instant.
    pub created_at: DateTime<Utc>,
    /// Row-update instant.
    pub updated_at: DateTime<Utc>,
}

impl InvestmentAccountProfile {
    /// Check the access age (0–120, at most one decimal place) and the notes'
    /// length.
    ///
    /// # Errors
    /// The first [`ValidationError`] found.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(age) = self.access_age {
            if age < Decimal::ZERO || age > Decimal::from(120) {
                return Err(ValidationError::Format {
                    field: "access_age",
                    reason: "must be between 0 and 120".to_owned(),
                });
            }
            if age.round_dp(1) != age {
                return Err(ValidationError::Format {
                    field: "access_age",
                    reason: "at most one decimal place (59.5 for 59½)".to_owned(),
                });
            }
        }
        check_text("notes", self.notes.as_deref(), MAX_SHORT_TEXT)
    }
}

/// The goals profile store (`ARCH-REPO-PER-AGGREGATE-1`).
#[async_trait::async_trait]
pub trait RetirementGoalsRepository: Send + Sync {
    /// The user's goals, if a row exists.
    async fn find(&self, user_id: UserId) -> Result<Option<RetirementGoals>, RepositoryError>;

    /// Insert or replace the user's goals.
    async fn save(&self, goals: &RetirementGoals) -> Result<(), RepositoryError>;
}

/// The investment account profile store (`ARCH-REPO-PER-AGGREGATE-1`).
#[async_trait::async_trait]
pub trait InvestmentAccountProfileRepository: Send + Sync {
    /// Every profile the user has saved.
    async fn list_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Vec<InvestmentAccountProfile>, RepositoryError>;

    /// Insert or update the profile for `profile.account_id` (one per account:
    /// a second save for the same account updates the first row).
    async fn save(&self, profile: &InvestmentAccountProfile) -> Result<(), RepositoryError>;
}

// ---------------------------------------------------------------------------
// Boundary parsing helpers: blank means "not set".
// ---------------------------------------------------------------------------

/// Parse an optional decimal (a percent or an age). Blank is `None`; a
/// trailing `%` is allowed.
///
/// # Errors
/// [`ValidationError::Format`] when the text is not a number.
pub fn parse_optional_decimal(
    field: &'static str,
    raw: &str,
) -> Result<Option<Decimal>, ValidationError> {
    let t = raw.trim().trim_end_matches('%').trim();
    if t.is_empty() {
        return Ok(None);
    }
    Decimal::from_str(t)
        .map(Some)
        .map_err(|_| ValidationError::Format {
            field,
            reason: format!("'{}' is not a number", raw.trim()),
        })
}

/// Parse an optional dollar amount. Blank is `None`; `$` and `,` are allowed.
///
/// # Errors
/// [`ValidationError::Money`] when the text is not an amount.
pub fn parse_optional_money(
    field: &'static str,
    raw: &str,
) -> Result<Option<Money>, ValidationError> {
    let t: String = raw
        .trim()
        .chars()
        .filter(|c| *c != '$' && *c != ',')
        .collect();
    if t.trim().is_empty() {
        return Ok(None);
    }
    Money::try_parse(field, &t).map(|m| Some(m.round_to_cents()))
}

/// Parse an optional whole number (a year or an age). Blank is `None`.
///
/// # Errors
/// [`ValidationError::Format`] when the text is not a whole number.
pub fn parse_optional_int(field: &'static str, raw: &str) -> Result<Option<i32>, ValidationError> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<i32>()
        .map(Some)
        .map_err(|_| ValidationError::Format {
            field,
            reason: format!("'{t}' is not a whole number"),
        })
}

/// Trim free text; blank is `None`.
#[must_use]
pub fn optional_text(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

fn check_year(field: &'static str, year: Option<i32>) -> Result<(), ValidationError> {
    match year {
        Some(y) => check_int_range(field, y, 1900, 2200),
        None => Ok(()),
    }
}

fn check_int_range(
    field: &'static str,
    value: i32,
    min: i32,
    max: i32,
) -> Result<(), ValidationError> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(ValidationError::Format {
            field,
            reason: format!("must be between {min} and {max}"),
        })
    }
}

fn check_percent(
    (field, min, max): PercentBounds,
    value: Option<Decimal>,
) -> Result<(), ValidationError> {
    match value {
        Some(v) if v < Decimal::from(min) || v > Decimal::from(max) => {
            Err(ValidationError::Format {
                field,
                reason: format!("must be between {min}% and {max}%"),
            })
        }
        _ => Ok(()),
    }
}

fn check_non_negative(field: &'static str, m: Money) -> Result<(), ValidationError> {
    if m.is_negative() {
        Err(ValidationError::Money {
            field,
            reason: "must not be negative".to_owned(),
        })
    } else {
        Ok(())
    }
}

fn check_text(field: &'static str, text: Option<&str>, max: usize) -> Result<(), ValidationError> {
    match text {
        Some(t) if t.chars().count() > max => Err(ValidationError::TooLong {
            field,
            max,
            actual: t.chars().count(),
        }),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
