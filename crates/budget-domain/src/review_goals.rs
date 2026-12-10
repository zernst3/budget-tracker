//! What the AI portfolio review is told about the owner's goals
//! (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §2, §3, §4, §7, §8; stage 4).
//!
//! A short, rounded set of figures picked from the deterministic
//! [`RetirementProjection`](crate::retirement_projection::RetirementProjection)
//! and the ledger's trailing cash flow. The review cites each one by id as
//! `[fig:ID]` and never writes the number itself. The app fills in the value
//! when it shows the review, so the model cannot misquote a projection
//! (`BUDGET-AI-1`).
//!
//! ## Rounded on purpose
//!
//! These are best estimates for the overall picture, not predictions: the
//! return, inflation, tax and withdrawal inputs can all change over decades
//! (owner, 2026-12-10). Balances, targets and gaps are rounded to the nearest
//! $1,000 and monthly amounts to the nearest $10, so no figure claims a
//! precision it does not have. The math underneath stays exact.
//!
//! A figure that cannot be computed is listed in [`ReviewGoals::not_computed`]
//! with the reason (the inputs it needs, or why it is undefined). It is never
//! given a stand-in value.

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

use crate::money::Money;
use crate::retirement_projection::{
    AccountAccessAtAge, Figure, OtherIncomeLine, RetirementProjection,
};
use crate::trailing_cash_flow::LedgerCashFlow;

/// What a [`ReviewFigure`]'s value means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FigureUnit {
    /// Dollars (a balance, target or gap).
    Dollars,
    /// Dollars a month.
    DollarsPerMonth,
    /// A count of months.
    Months,
    /// A percentage (5 = 5%).
    Percent,
    /// A calendar year.
    Year,
}

/// One figure the review may cite as `[fig:ID]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFigure {
    /// Stable id, unique within one [`ReviewGoals`] (e.g. `balance_55_mid`).
    pub id: String,
    /// What it is, in plain words.
    pub label: String,
    /// The value, already rounded for display.
    pub value: Decimal,
    /// Its unit.
    pub unit: FigureUnit,
}

/// A figure that could not be computed, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotComputed {
    /// What it would have been.
    pub label: String,
    /// The inputs it needs, or why it is undefined.
    pub reason: String,
}

/// One account's access at one retirement age.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessAtAge {
    /// The retirement age.
    pub age: i32,
    /// The account and its access.
    pub account: AccountAccessAtAge,
}

/// Everything about the owner's goals the review is given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewGoals {
    /// The year the spending targets are expressed in ("base-year dollars").
    pub base_year: Option<i32>,
    /// The retirement ages a projection was computed for, low end first.
    pub retirement_ages: Vec<i32>,
    /// `true` when a retirement tax rate was entered (income figures are then
    /// after tax); `false` means every income figure is before tax.
    pub after_tax: bool,
    /// The citable figures, in a fixed order.
    pub figures: Vec<ReviewFigure>,
    /// Figures that could not be computed.
    pub not_computed: Vec<NotComputed>,
    /// Each investment account's access at each retirement age entered.
    pub access: Vec<AccessAtAge>,
    /// Accounts whose saved value is estimated or partial.
    pub estimated_accounts: Vec<String>,
    /// Saved values left out because they are not investment accounts.
    pub not_investment_accounts: Vec<String>,
    /// Investment accounts with no saved value on the latest day.
    pub accounts_without_value: Vec<String>,
    /// Social Security, pension and partner income, as entered.
    pub other_income: Vec<OtherIncomeLine>,
}

impl ReviewGoals {
    /// The figure with this id, if any.
    #[must_use]
    pub fn figure(&self, id: &str) -> Option<&ReviewFigure> {
        self.figures.iter().find(|f| f.id == id)
    }
}

impl ReviewFigure {
    /// The value as the owner reads it: `≈$346,000`, `≈$2,670 a month`,
    /// `1.5 months`, `6%`, `2036`. Money is marked `≈` because it is rounded.
    #[must_use]
    pub fn display(&self) -> String {
        match self.unit {
            FigureUnit::Dollars => format!("≈{}", dollars(self.value)),
            FigureUnit::DollarsPerMonth => format!("≈{} a month", dollars(self.value)),
            FigureUnit::Months => format!("{} months", self.value.normalize()),
            FigureUnit::Percent => format!("{}%", self.value.normalize()),
            FigureUnit::Year => self.value.normalize().to_string(),
        }
    }
}

/// Whole dollars with thousands separators: `-$12,000`, `$346,000`.
fn dollars(value: Decimal) -> String {
    let whole = value
        .round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero)
        .abs()
        .normalize()
        .to_string();
    let mut grouped = String::with_capacity(whole.len() + whole.len() / 3);
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(c);
    }
    let sign = if value.is_sign_negative() && !value.is_zero() {
        "-"
    } else {
        ""
    };
    format!("{sign}${grouped}")
}

/// A piece of review text: plain text, or a `[fig:ID]` citation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextPart<'a> {
    /// Text shown as written.
    Text(&'a str),
    /// A `[fig:ID]` citation; carries the id.
    Figure(&'a str),
}

/// The tag a review cites a figure with: `[fig:ID]`.
pub const FIGURE_TAG_OPEN: &str = "[fig:";

/// Split review text into plain text and `[fig:ID]` citations, in order.
///
/// An id is one or more of `a-z`, `0-9` and `_`. Anything else that starts
/// with `[fig:` (no closing bracket, an empty id, other characters) stays
/// plain text, so it is shown as written and never matched to a figure.
#[must_use]
pub fn split_figure_tags(text: &str) -> Vec<TextPart<'_>> {
    let mut parts = Vec::new();
    let mut rest = text;
    let mut plain_from = 0;
    let mut offset = 0;
    while let Some(start) = rest.find(FIGURE_TAG_OPEN) {
        let after = &rest[start + FIGURE_TAG_OPEN.len()..];
        let id_len = after
            .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
            .unwrap_or(after.len());
        let closes = after[id_len..].starts_with(']');
        if id_len > 0 && closes {
            let tag_start = offset + start;
            if tag_start > plain_from {
                parts.push(TextPart::Text(&text[plain_from..tag_start]));
            }
            parts.push(TextPart::Figure(&after[..id_len]));
            let consumed = start + FIGURE_TAG_OPEN.len() + id_len + 1;
            offset += consumed;
            plain_from = offset;
            rest = &rest[consumed..];
        } else {
            let skip = start + FIGURE_TAG_OPEN.len();
            offset += skip;
            rest = &rest[skip..];
        }
    }
    if plain_from < text.len() {
        parts.push(TextPart::Text(&text[plain_from..]));
    }
    parts
}

/// What [`review_goals`] reads besides the projection.
#[derive(Debug, Clone, Copy)]
pub struct ReviewGoalsInputs<'a> {
    /// The ledger's trailing cash flow, if it was read.
    pub cash_flow: Option<&'a LedgerCashFlow>,
    /// The reserved cash buffer (the emergency fund).
    pub buffer_total: Money,
    /// Saved values left out because they are not investment accounts.
    pub not_investment_accounts: &'a [String],
    /// Investment accounts with no saved value on the latest day.
    pub accounts_without_value: &'a [String],
}

/// Pick and round the figures the review is given. Pure and deterministic.
#[must_use]
pub fn review_goals(p: &RetirementProjection, inputs: ReviewGoalsInputs<'_>) -> ReviewGoals {
    let mut out = Builder::default();
    out.inputs(p);
    out.today(p, inputs);
    let mut access = Vec::new();
    for slot in &p.ages {
        let end = end_word(slot.end);
        match &slot.projection {
            Figure::Value(age) => {
                out.age(age);
                access.extend(age.access.iter().map(|a| AccessAtAge {
                    age: age.age,
                    account: a.clone(),
                }));
            }
            other => out.gap(&format!("Retirement at the {end} age"), other),
        }
    }
    out.targets(p);
    out.years_to_target(p);
    let retirement_ages = p
        .ages
        .iter()
        .filter_map(|s| s.projection.value().map(|a| a.age))
        .collect();
    ReviewGoals {
        base_year: p.spending_base_year,
        retirement_ages,
        after_tax: p.retirement_tax_rate_pct.is_some(),
        figures: out.figures,
        not_computed: out.not_computed,
        access,
        estimated_accounts: p.estimated_accounts.clone(),
        not_investment_accounts: inputs.not_investment_accounts.to_vec(),
        accounts_without_value: inputs.accounts_without_value.to_vec(),
        other_income: p.other_income.clone(),
    }
}

mod builder;

#[cfg(test)]
use builder::round_to;
use builder::{Builder, end_word};

#[cfg(test)]
mod tests;
