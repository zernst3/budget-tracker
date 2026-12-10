//! Goals and account-profile validation and parsing (`ORCH-NEW-PATH-TESTS-1`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use chrono::Utc;
use rust_decimal::Decimal;

use super::{
    DEFAULT_ACCESS_AGE, InvestmentAccountKind, InvestmentAccountProfile, OptionalRange,
    RetirementGoals, monthly_rate_pct, optional_text, parse_optional_decimal, parse_optional_int,
    parse_optional_money,
};
use crate::error::ValidationError;
use crate::ids::{AccountId, InvestmentAccountProfileId, UserId};
use crate::money::Money;

fn goals() -> RetirementGoals {
    RetirementGoals::empty(UserId::generate(), Utc::now())
}

fn field_of(e: &ValidationError) -> &'static str {
    match e {
        ValidationError::Empty { field }
        | ValidationError::TooLong { field, .. }
        | ValidationError::Format { field, .. }
        | ValidationError::Money { field, .. } => field,
    }
}

#[test]
fn an_empty_profile_is_valid() {
    assert_eq!(goals().validate(), Ok(()));
}

#[test]
fn a_full_profile_is_valid() {
    let mut g = goals();
    g.birth_year = Some(1985);
    g.retirement_age = OptionalRange::new(Some(50), Some(55));
    g.target_monthly_spending = OptionalRange::new(
        Some(Money::from_major(8_000)),
        Some(Money::from_major(10_000)),
    );
    g.spending_base_year = Some(2026);
    g.inflation_pct = Some(Decimal::new(3, 0));
    g.nominal_return_pct = OptionalRange::new(Some(Decimal::new(5, 0)), Some(Decimal::new(8, 0)));
    g.withdrawal_rate_pct = OptionalRange::new(Some(Decimal::new(5, 0)), Some(Decimal::new(6, 0)));
    g.retirement_tax_rate_pct = Some(Decimal::new(15, 0));
    g.standing_rules = Some("Keep the buffer in cash.".to_owned());
    assert_eq!(g.validate(), Ok(()));
}

#[test]
fn a_reversed_range_names_its_field() {
    let mut g = goals();
    g.withdrawal_rate_pct = OptionalRange::new(Some(Decimal::new(6, 0)), Some(Decimal::new(5, 0)));
    assert_eq!(field_of(&g.validate().unwrap_err()), "withdrawal_rate_pct");

    let mut g = goals();
    g.retirement_age = OptionalRange::new(Some(56), Some(50));
    assert_eq!(field_of(&g.validate().unwrap_err()), "retirement_age");
}

#[test]
fn one_end_of_a_range_alone_is_fine() {
    let mut g = goals();
    g.withdrawal_rate_pct = OptionalRange::new(None, Some(Decimal::new(6, 0)));
    assert_eq!(g.validate(), Ok(()));
}

#[test]
fn out_of_bounds_values_are_rejected() {
    let mut g = goals();
    g.withdrawal_rate_pct = OptionalRange::new(Some(Decimal::new(-1, 0)), None);
    assert_eq!(field_of(&g.validate().unwrap_err()), "withdrawal_rate_pct");

    let mut g = goals();
    g.birth_year = Some(1800);
    assert_eq!(field_of(&g.validate().unwrap_err()), "birth_year");

    let mut g = goals();
    g.pension.monthly = Some(Money::from_major(-1));
    assert_eq!(field_of(&g.validate().unwrap_err()), "pension_monthly");

    let mut g = goals();
    g.standing_rules = Some("x".repeat(super::MAX_LONG_TEXT + 1));
    assert!(matches!(g.validate(), Err(ValidationError::TooLong { .. })));
}

#[test]
fn the_monthly_withdrawal_is_a_twelfth_of_the_annual_rate() {
    // 6% a year of the balance = 0.5% a month; 5% = 0.41666...%.
    assert_eq!(monthly_rate_pct(Decimal::new(6, 0)), Decimal::new(5, 1));
    assert_eq!(
        monthly_rate_pct(Decimal::new(5, 0)).round_dp(4),
        Decimal::new(4167, 4)
    );
    let mut g = goals();
    g.withdrawal_rate_pct = OptionalRange::new(Some(Decimal::new(5, 0)), Some(Decimal::new(6, 0)));
    let m = g.monthly_withdrawal_pct();
    assert_eq!(m.high, Some(Decimal::new(5, 1)));
}

#[test]
fn parsing_treats_blank_as_not_set() {
    assert_eq!(parse_optional_decimal("inflation_pct", "  "), Ok(None));
    assert_eq!(
        parse_optional_decimal("inflation_pct", "2.5%"),
        Ok(Some(Decimal::new(25, 1)))
    );
    assert!(parse_optional_decimal("inflation_pct", "abc").is_err());
    assert_eq!(parse_optional_int("birth_year", ""), Ok(None));
    assert!(parse_optional_int("birth_year", "19x5").is_err());
    assert_eq!(
        parse_optional_money("pension_monthly", "$1,250.5"),
        Ok(Some(Money::from_minor(125_050)))
    );
    assert_eq!(parse_optional_money("pension_monthly", ""), Ok(None));
    assert_eq!(optional_text("  "), None);
    assert_eq!(optional_text(" a "), Some("a".to_owned()));
}

#[test]
fn account_kinds_round_trip_through_their_codes() {
    for kind in InvestmentAccountKind::ALL {
        assert_eq!(
            InvestmentAccountKind::parse_optional(kind.code()),
            Ok(Some(kind))
        );
    }
    assert_eq!(InvestmentAccountKind::parse_optional(""), Ok(None));
    assert!(InvestmentAccountKind::parse_optional("pension").is_err());
}

fn profile(age: Option<Decimal>) -> InvestmentAccountProfile {
    let now = Utc::now();
    InvestmentAccountProfile {
        id: InvestmentAccountProfileId::generate(),
        user_id: UserId::generate(),
        account_id: AccountId::generate(),
        kind: Some(InvestmentAccountKind::Traditional401k),
        access_age: age,
        rule_of_55_eligible: Some(true),
        notes: None,
        created_at: now,
        updated_at: now,
    }
}

#[test]
fn access_age_takes_halves_but_not_hundredths() {
    assert_eq!(DEFAULT_ACCESS_AGE, Decimal::new(595, 1));
    assert_eq!(profile(Some(DEFAULT_ACCESS_AGE)).validate(), Ok(()));
    assert_eq!(profile(None).validate(), Ok(()));
    assert!(profile(Some(Decimal::new(5955, 2))).validate().is_err());
    assert!(profile(Some(Decimal::new(130, 0))).validate().is_err());
}
