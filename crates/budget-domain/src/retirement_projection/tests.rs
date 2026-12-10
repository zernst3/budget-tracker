//! Projection behaviour (`ORCH-NEW-PATH-TESTS-1`): hand-checked figures, every
//! missing-input path, the undefined cases, and property-style checks.
//!
//! The fixture is made up: a balance of $100,000, $1,000 a month of savings,
//! a 6% return, starting January 2026 so that age 50 (birth year 1986) is
//! exactly 120 months away. Expected values were worked out independently
//! with 50-digit decimal arithmetic (see the comments).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::many_single_char_names
)]

use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;

use super::ProjectionInput as I;
use super::*;
use crate::ids::UserId;
use crate::retirement::{InvestmentAccountKind, OptionalRange, OtherIncome};

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn m(s: &str) -> Money {
    Money::from_decimal(d(s))
}

fn day(y: i32, mo: u32, dd: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, mo, dd).unwrap()
}

fn profile(
    kind: InvestmentAccountKind,
    access_age: Option<&str>,
    rule_of_55: Option<bool>,
) -> AccountProfileState {
    AccountProfileState::Profile {
        kind: Some(kind),
        access_age: access_age.map(d),
        rule_of_55_eligible: rule_of_55,
    }
}

fn account(label: &str, value: &str, profile: AccountProfileState) -> AccountBalance {
    AccountBalance {
        label: label.to_owned(),
        value: m(value),
        basis: AccountValueBasis::Reported,
        profile,
    }
}

/// $100,000 across four accounts.
fn accounts() -> Vec<AccountBalance> {
    vec![
        account(
            "Brokerage",
            "40000",
            profile(InvestmentAccountKind::Taxable, None, None),
        ),
        account(
            "Work 401k",
            "30000",
            profile(
                InvestmentAccountKind::Traditional401k,
                Some("59.5"),
                Some(true),
            ),
        ),
        account(
            "Roth",
            "20000",
            profile(InvestmentAccountKind::RothIra, Some("59.5"), None),
        ),
        account("Old plan", "10000", AccountProfileState::NoProfile),
    ]
}

fn full_goals() -> RetirementGoals {
    let mut g = RetirementGoals::empty(UserId::generate(), Utc::now());
    g.birth_year = Some(1986);
    g.retirement_age = OptionalRange::new(Some(50), Some(55));
    g.target_monthly_spending = OptionalRange::new(Some(m("8000")), Some(m("10000")));
    g.spending_base_year = Some(2026);
    g.inflation_pct = Some(d("3"));
    g.nominal_return_pct = OptionalRange::new(Some(d("4")), Some(d("8")));
    g.withdrawal_rate_pct = OptionalRange::new(Some(d("5")), Some(d("6")));
    g.retirement_tax_rate_pct = Some(d("20"));
    g
}

fn inputs(goals: RetirementGoals) -> ProjectionInputs {
    ProjectionInputs {
        goals,
        accounts: accounts(),
        balances_as_of: Some(day(2026, 1, 14)),
        savings: Some(MonthlySavings {
            amount: m("1000"),
            months_observed: 12,
        }),
        today: day(2026, 1, 15),
    }
}

fn age(p: &RetirementProjection, end: RangeEnd) -> &AgeProjection {
    p.ages
        .iter()
        .find(|s| s.end == end)
        .and_then(|s| s.projection.value())
        .unwrap()
}

fn scenario(a: &AgeProjection, s: Scenario) -> &ScenarioAtAge {
    a.scenarios.iter().find(|x| x.scenario == s).unwrap()
}

fn income(s: &ScenarioAtAge, w: RangeEnd) -> &IncomeAtRate {
    s.incomes.iter().find(|i| i.rate == w).unwrap()
}

fn gap(s: &ScenarioAtAge, spending: RangeEnd, rate: RangeEnd) -> &GapToTarget {
    s.gaps
        .iter()
        .find(|g| g.spending == spending && g.rate == rate)
        .unwrap()
}

fn target(a: &AgeProjection, spending: RangeEnd, rate: RangeEnd) -> &TargetBalance {
    a.targets
        .iter()
        .find(|t| t.spending == spending && t.rate == rate)
        .unwrap()
}

fn missing<T>(f: &Figure<T>) -> Vec<ProjectionInput> {
    f.missing().to_vec()
}

/// A 6% scenario: both return ends 6%, so Low = Mid = High = 6%.
fn six_percent() -> RetirementProjection {
    let mut g = full_goals();
    g.nominal_return_pct = OptionalRange::new(Some(d("6")), Some(d("6")));
    project_retirement(&inputs(g))
}

// ---------------------------------------------------------------------------
// Hand-checked figures
// ---------------------------------------------------------------------------

#[test]
fn balance_income_target_and_gap_at_50_match_the_hand_calculation() {
    let p = six_percent();
    let a50 = age(&p, RangeEnd::Low);
    assert_eq!(a50.age, 50);
    assert_eq!(a50.retirement_year, Figure::Value(2036));
    assert_eq!(a50.months_until, Figure::Value(120));

    let mid = scenario(a50, Scenario::Mid);
    // 100,000 · 1.005^120 + 1,000 · (1.005^120 − 1)/0.005 = 345,819.02
    assert_eq!(mid.balance, Figure::Value(m("345819.02")));

    // 6%: 345,819.02 × 0.005 = 1,729.10 a month in 2036 dollars;
    // ÷ 1.03^10 = 1,286.61 in 2026 dollars; × 0.8 after tax = 1,029.29.
    let w6 = income(mid, RangeEnd::High);
    assert_eq!(w6.at_balance.gross_nominal, Figure::Value(m("1729.10")));
    assert_eq!(w6.at_balance.gross_real, Figure::Value(m("1286.61")));
    assert_eq!(w6.at_balance.net_real, Figure::Value(m("1029.29")));
    assert!(w6.after_tax);
    // Nothing counted as other income: the total is the after-tax withdrawal.
    assert_eq!(w6.total_real, Figure::Value(m("1029.29")));
    // 5%: 1,440.91 nominal, 857.74 after tax in 2026 dollars.
    let w5 = income(mid, RangeEnd::Low);
    assert_eq!(w5.at_balance.gross_nominal, Figure::Value(m("1440.91")));
    assert_eq!(w5.at_balance.net_real, Figure::Value(m("857.74")));

    // Target at $8,000 net, 20% tax, 6%: 8,000 / 0.8 × 12 / 0.06 = 2,000,000
    // in 2026 dollars; × 1.03^10 = 2,687,832.76 in 2036 dollars.
    let t = target(a50, RangeEnd::Low, RangeEnd::High);
    assert_eq!(t.real, Figure::Value(m("2000000.00")));
    assert_eq!(t.nominal, Figure::Value(m("2687832.76")));
    assert!(t.grossed_up_for_tax);
    // $10,000 at 5%: 10,000 / 0.8 × 12 / 0.05 × 1.03^10 = 4,031,749.14.
    let t_hi = target(a50, RangeEnd::High, RangeEnd::Low);
    assert_eq!(t_hi.nominal, Figure::Value(m("4031749.14")));

    // Gap 2,687,832.76 − 345,819.02; total saving needed
    // (2,687,832.76 − 100,000 · 1.005^120) / 163.879 = 15,291.09 a month,
    // of which 14,291.09 is beyond today's 1,000.
    let g = gap(mid, RangeEnd::Low, RangeEnd::High);
    assert_eq!(g.gap, Figure::Value(m("2342013.74")));
    assert_eq!(g.monthly_saving_needed, Figure::Value(m("15291.09")));
    assert_eq!(g.extra_monthly_saving, Figure::Value(m("14291.09")));
}

#[test]
fn market_drops_cut_income_not_the_balance() {
    let p = six_percent();
    let mid = scenario(age(&p, RangeEnd::Low), Scenario::Mid);
    let w6 = income(mid, RangeEnd::High);
    assert_eq!(w6.after_drops.len(), 2);
    // −20%: 1,029.29-ish × 0.8 = 823.43 after tax in 2026 dollars.
    assert_eq!(w6.after_drops[0].net_real, Figure::Value(m("823.43")));
    // −30%: 1,729.10 × 0.7 = 1,210.37 nominal; 720.50 after tax in 2026 $.
    assert_eq!(w6.after_drops[1].gross_nominal, Figure::Value(m("1210.37")));
    assert_eq!(w6.after_drops[1].net_real, Figure::Value(m("720.50")));
    // The balance figure itself is unchanged by the drop cases.
    assert_eq!(mid.balance, Figure::Value(m("345819.02")));
}

#[test]
fn counted_other_income_is_added_as_entered() {
    let mut g = full_goals();
    g.nominal_return_pct = OptionalRange::new(Some(d("6")), Some(d("6")));
    g.social_security = OtherIncome {
        include: Some(true),
        monthly: Some(m("1500")),
    };
    g.pension = OtherIncome {
        include: Some(false),
        monthly: Some(m("900")),
    };
    let p = project_retirement(&inputs(g));
    let w6 = income(
        scenario(age(&p, RangeEnd::Low), Scenario::Mid),
        RangeEnd::High,
    );
    // 1,029.29 + 1,500 (the pension is marked "do not count").
    assert_eq!(w6.total_real, Figure::Value(m("2529.29")));
    assert_eq!(
        p.other_income[0].status,
        OtherIncomeStatus::Counted(m("1500"))
    );
    assert_eq!(p.other_income[1].status, OtherIncomeStatus::NotCounted);
    assert_eq!(p.other_income[2].status, OtherIncomeStatus::NotDecided);
}

#[test]
fn years_to_target_finds_the_first_month_against_an_inflating_target() {
    let mut g = full_goals();
    g.nominal_return_pct = OptionalRange::new(Some(d("6")), Some(d("6")));
    // $1,000 net at 20% tax and 6%: 1,000 / 0.8 × 12 / 0.06 = 250,000 in
    // 2026 dollars, inflating 3% each January.
    g.target_monthly_spending = OptionalRange::new(Some(m("1000")), Some(m("10000")));
    let p = project_retirement(&inputs(g));
    let row = p
        .years_to_target
        .iter()
        .find(|y| {
            y.scenario == Scenario::Mid && y.spending == RangeEnd::Low && y.rate == RangeEnd::High
        })
        .unwrap();
    // Month 113: June 2035, the year the owner turns 49.
    assert_eq!(
        row.reached,
        Figure::Value(Some(TargetReached {
            months: 113,
            year: 2035,
            month: 6,
            age: Some(49),
        }))
    );
    // $10,000 at 5% (4.5M in 2026 dollars) is not reached within 60 years.
    let far = p
        .years_to_target
        .iter()
        .find(|y| {
            y.scenario == Scenario::Mid && y.spending == RangeEnd::High && y.rate == RangeEnd::Low
        })
        .unwrap();
    assert_eq!(far.reached, Figure::Value(None));
}

#[test]
fn bridge_splits_by_access_at_each_age() {
    let p = six_percent();
    let a50 = age(&p, RangeEnd::Low);
    let access: Vec<Access> = a50.access.iter().map(|a| a.access).collect();
    assert_eq!(
        access,
        vec![
            Access::Reachable(ReachableBecause::Taxable),
            Access::Locked(d("59.5")),
            Access::Partly,
            Access::Unknown(UnknownBecause::NoProfile),
        ]
    );
    let split = scenario(a50, Scenario::Mid).bridge.value().unwrap().clone();
    // Each account × 1.005^120 = × 1.8193967.
    assert_eq!(split.reachable, m("72775.87"));
    assert_eq!(split.locked, m("54581.90"));
    assert_eq!(split.partly, m("36387.93"));
    assert_eq!(split.unknown, m("18193.97"));
    // The savings part: 1,000 × 163.879347.
    assert_eq!(split.new_savings, m("163879.35"));
    let total = split.reachable + split.locked + split.partly + split.unknown + split.new_savings;
    assert_eq!(total, m("345819.02"));

    // At 55 the rule-of-55 401(k) becomes reachable.
    let a55 = age(&p, RangeEnd::High);
    assert_eq!(
        a55.access[1].access,
        Access::Reachable(ReachableBecause::RuleOf55)
    );
    let split55 = scenario(a55, Scenario::Mid).bridge.value().unwrap().clone();
    assert_eq!(split55.locked, Money::ZERO);
}

#[test]
fn access_rules() {
    use InvestmentAccountKind as K;
    // Rule of 55 needs both the flag and an age of 55 or more.
    assert_eq!(
        access_at(profile(K::Traditional401k, Some("59.5"), Some(true)), 54),
        Access::Locked(d("59.5"))
    );
    assert_eq!(
        access_at(profile(K::Traditional401k, Some("59.5"), Some(false)), 55),
        Access::Locked(d("59.5"))
    );
    assert_eq!(
        access_at(profile(K::Traditional401k, None, None), 55),
        Access::Unknown(UnknownBecause::NoAccessAge)
    );
    // An IRA never gets the rule of 55.
    assert_eq!(
        access_at(profile(K::TraditionalIra, Some("59.5"), Some(true)), 56),
        Access::Locked(d("59.5"))
    );
    assert_eq!(
        access_at(profile(K::Hsa, Some("50"), None), 50),
        Access::Reachable(ReachableBecause::AccessAge(d("50")))
    );
    assert_eq!(
        access_at(profile(K::Roth401k, Some("59.5"), Some(true)), 58),
        Access::Partly
    );
    assert_eq!(
        access_at(AccountProfileState::NoAccountRecord, 50),
        Access::Unknown(UnknownBecause::NoAccountRecord)
    );
    assert_eq!(
        access_at(
            AccountProfileState::Profile {
                kind: None,
                access_age: Some(d("59.5")),
                rule_of_55_eligible: None,
            },
            50
        ),
        Access::Unknown(UnknownBecause::NoKind)
    );
}

// ---------------------------------------------------------------------------
// Missing inputs
// ---------------------------------------------------------------------------

#[test]
fn an_empty_profile_computes_nothing_and_names_every_input() {
    let mut i = inputs(RetirementGoals::empty(UserId::generate(), Utc::now()));
    i.accounts.clear();
    i.savings = None;
    let p = project_retirement(&i);
    assert_eq!(
        p.missing,
        vec![
            I::BirthYear,
            I::RetirementAgeLow,
            I::RetirementAgeHigh,
            I::NominalReturnLow,
            I::NominalReturnHigh,
            I::WithdrawalRateLow,
            I::WithdrawalRateHigh,
            I::TargetSpendingLow,
            I::TargetSpendingHigh,
            I::SpendingBaseYear,
            I::Inflation,
            I::RetirementTaxRate,
            I::InvestmentBalances,
            I::MonthlySavings,
        ]
    );
    assert_eq!(missing(&p.ages[0].projection), vec![I::RetirementAgeLow]);
    assert_eq!(missing(&p.ages[1].projection), vec![I::RetirementAgeHigh]);
    assert_eq!(missing(&p.current_balance), vec![I::InvestmentBalances]);
    assert_eq!(missing(&p.monthly_savings), vec![I::MonthlySavings]);
    for y in &p.years_to_target {
        assert!(y.reached.value().is_none());
        assert!(y.reached.missing().contains(&I::InvestmentBalances));
    }
}

#[test]
fn each_missing_input_is_named_on_the_figures_that_need_it() {
    let base = full_goals();

    // No birth year: nothing at an age, but years-to-target still works.
    let mut g = base.clone();
    g.birth_year = None;
    let p = project_retirement(&inputs(g));
    let a = age(&p, RangeEnd::Low);
    assert_eq!(missing(&a.months_until), vec![I::BirthYear]);
    let s = scenario(a, Scenario::Low);
    assert_eq!(missing(&s.balance), vec![I::BirthYear]);
    assert_eq!(
        missing(&income(s, RangeEnd::Low).at_balance.gross_nominal),
        vec![I::BirthYear]
    );
    assert!(
        p.years_to_target
            .iter()
            .all(|y| y.reached.value().is_some())
    );
    assert_eq!(p.missing, vec![I::BirthYear]);

    // No savings.
    let mut i = inputs(base.clone());
    i.savings = None;
    let p = project_retirement(&i);
    let s = scenario(age(&p, RangeEnd::Low), Scenario::Low);
    assert_eq!(missing(&s.balance), vec![I::MonthlySavings]);
    assert_eq!(missing(&s.bridge), vec![I::MonthlySavings]);
    assert_eq!(p.missing, vec![I::MonthlySavings]);

    // No account values.
    let mut i = inputs(base.clone());
    i.accounts.clear();
    let p = project_retirement(&i);
    let s = scenario(age(&p, RangeEnd::Low), Scenario::High);
    assert_eq!(missing(&s.balance), vec![I::InvestmentBalances]);
    assert_eq!(
        missing(&gap(s, RangeEnd::Low, RangeEnd::Low).gap),
        vec![I::InvestmentBalances]
    );

    // Only the low return: Mid and High name the high end.
    let mut g = base.clone();
    g.nominal_return_pct = OptionalRange::new(Some(d("5")), None);
    let p = project_retirement(&inputs(g));
    let a = age(&p, RangeEnd::Low);
    assert!(scenario(a, Scenario::Low).balance.value().is_some());
    assert_eq!(
        missing(&scenario(a, Scenario::Mid).balance),
        vec![I::NominalReturnHigh]
    );
    assert_eq!(
        missing(&scenario(a, Scenario::High).annual_return_pct),
        vec![I::NominalReturnHigh]
    );
}

#[test]
fn missing_rates_targets_and_years_are_named() {
    let base = full_goals();

    // No inflation: nominal income yes; 2026-dollar income and the year-Y
    // target no. The 2026-dollar target needs no inflation.
    let mut g = base.clone();
    g.inflation_pct = None;
    let p = project_retirement(&inputs(g));
    let a = age(&p, RangeEnd::Low);
    let w = income(scenario(a, Scenario::Low), RangeEnd::Low);
    assert!(w.at_balance.gross_nominal.value().is_some());
    assert_eq!(missing(&w.at_balance.gross_real), vec![I::Inflation]);
    assert_eq!(missing(&w.at_balance.net_real), vec![I::Inflation]);
    let t = target(a, RangeEnd::Low, RangeEnd::Low);
    assert!(t.real.value().is_some());
    assert_eq!(missing(&t.nominal), vec![I::Inflation]);

    // No base year (the form pre-fills it, but it can be cleared).
    let mut g = base.clone();
    g.spending_base_year = None;
    let p = project_retirement(&inputs(g));
    let a = age(&p, RangeEnd::Low);
    assert_eq!(
        missing(&target(a, RangeEnd::Low, RangeEnd::Low).nominal),
        vec![I::SpendingBaseYear]
    );

    // No withdrawal rate: no income at all (no fallback rule).
    let mut g = base.clone();
    g.withdrawal_rate_pct = OptionalRange::default();
    let p = project_retirement(&inputs(g));
    for slot in &p.ages {
        for s in &slot.projection.value().unwrap().scenarios {
            for (w, inc) in BOTH_ENDS.iter().zip(&s.incomes) {
                let want = if *w == RangeEnd::Low {
                    I::WithdrawalRateLow
                } else {
                    I::WithdrawalRateHigh
                };
                assert_eq!(missing(&inc.at_balance.gross_nominal), vec![want]);
                assert_eq!(missing(&inc.total_real), vec![want]);
            }
        }
    }

    // No spending target.
    let mut g = base.clone();
    g.target_monthly_spending = OptionalRange::new(None, Some(m("10000")));
    let p = project_retirement(&inputs(g));
    let a = age(&p, RangeEnd::Low);
    assert_eq!(
        missing(&target(a, RangeEnd::Low, RangeEnd::High).real),
        vec![I::TargetSpendingLow]
    );
    assert!(
        target(a, RangeEnd::High, RangeEnd::High)
            .real
            .value()
            .is_some()
    );

    // Several at once: the figure names all of them, sorted.
    let mut g = base.clone();
    g.birth_year = None;
    g.nominal_return_pct = OptionalRange::default();
    let mut i = inputs(g);
    i.savings = None;
    let p = project_retirement(&i);
    assert_eq!(
        missing(&scenario(age(&p, RangeEnd::Low), Scenario::Mid).balance),
        vec![
            I::BirthYear,
            I::NominalReturnLow,
            I::NominalReturnHigh,
            I::MonthlySavings
        ]
    );
}

#[test]
fn without_a_tax_rate_figures_stay_pre_tax_and_say_so() {
    let mut g = full_goals();
    g.nominal_return_pct = OptionalRange::new(Some(d("6")), Some(d("6")));
    g.retirement_tax_rate_pct = None;
    let p = project_retirement(&inputs(g));
    let a = age(&p, RangeEnd::Low);
    let w = income(scenario(a, Scenario::Mid), RangeEnd::High);
    assert_eq!(missing(&w.at_balance.net_real), vec![I::RetirementTaxRate]);
    assert!(!w.after_tax);
    assert_eq!(w.total_real, Figure::Value(m("1286.61")));
    // Not grossed up: 8,000 × 12 / 0.06 = 1,600,000.
    let t = target(a, RangeEnd::Low, RangeEnd::High);
    assert!(!t.grossed_up_for_tax);
    assert_eq!(t.real, Figure::Value(m("1600000.00")));
    assert_eq!(p.missing, vec![I::RetirementTaxRate]);
}

#[test]
fn an_included_source_without_an_amount_is_missing_not_zero() {
    let mut g = full_goals();
    g.social_security = OtherIncome {
        include: Some(true),
        monthly: None,
    };
    g.partner_income = OtherIncome {
        include: Some(true),
        monthly: None,
    };
    let p = project_retirement(&inputs(g));
    let w = income(
        scenario(age(&p, RangeEnd::Low), Scenario::Low),
        RangeEnd::Low,
    );
    assert!(w.at_balance.net_real.value().is_some());
    assert_eq!(
        missing(&w.total_real),
        vec![I::SocialSecurityMonthly, I::PartnerIncomeMonthly]
    );
    assert_eq!(
        p.missing,
        vec![I::SocialSecurityMonthly, I::PartnerIncomeMonthly]
    );
    assert_eq!(p.other_income[0].status, OtherIncomeStatus::MissingAmount);
}

#[test]
fn one_age_end_gives_one_projection_and_names_the_other() {
    let mut g = full_goals();
    g.retirement_age = OptionalRange::new(Some(52), None);
    let p = project_retirement(&inputs(g));
    assert_eq!(p.ages.len(), 2);
    assert_eq!(age(&p, RangeEnd::Low).age, 52);
    assert_eq!(
        missing(&p.ages[1].projection),
        vec![ProjectionInput::RetirementAgeHigh]
    );
    assert_eq!(p.missing, vec![ProjectionInput::RetirementAgeHigh]);

    // The same age at both ends is projected once.
    let mut g = full_goals();
    g.retirement_age = OptionalRange::new(Some(55), Some(55));
    let p = project_retirement(&inputs(g));
    assert_eq!(p.ages.len(), 1);
    assert!(p.missing.is_empty());
}

// ---------------------------------------------------------------------------
// Undefined values
// ---------------------------------------------------------------------------

#[test]
fn a_zero_withdrawal_rate_or_full_tax_is_undefined_not_a_crash() {
    let mut g = full_goals();
    g.withdrawal_rate_pct = OptionalRange::new(Some(Decimal::ZERO), Some(d("6")));
    let p = project_retirement(&inputs(g));
    let a = age(&p, RangeEnd::Low);
    assert_eq!(
        target(a, RangeEnd::Low, RangeEnd::Low).real,
        Figure::Undefined(Undefined::ZeroWithdrawalRate)
    );
    // Income at 0% is a real zero.
    let w0 = income(scenario(a, Scenario::Low), RangeEnd::Low);
    assert_eq!(w0.at_balance.gross_nominal, Figure::Value(Money::ZERO));

    let mut g = full_goals();
    g.retirement_tax_rate_pct = Some(d("100"));
    let p = project_retirement(&inputs(g));
    let a = age(&p, RangeEnd::Low);
    assert_eq!(
        target(a, RangeEnd::Low, RangeEnd::Low).real,
        Figure::Undefined(Undefined::FullTaxRate)
    );
}

#[test]
fn an_age_already_reached_has_no_months_to_save() {
    let mut g = full_goals();
    g.birth_year = Some(1970); // turns 50 in 2020, before "today"
    let p = project_retirement(&inputs(g));
    let a = age(&p, RangeEnd::Low);
    assert_eq!(a.months_until, Figure::Value(0));
    let s = scenario(a, Scenario::Mid);
    assert_eq!(s.balance, Figure::Value(m("100000.00")));
    let g = gap(s, RangeEnd::High, RangeEnd::Low);
    assert!(g.gap.value().unwrap().is_positive());
    assert_eq!(
        g.extra_monthly_saving,
        Figure::Undefined(Undefined::NoMonthsLeft)
    );
}

#[test]
fn extreme_inputs_are_too_large_not_a_panic() {
    let mut g = full_goals();
    g.birth_year = Some(2200);
    g.retirement_age = OptionalRange::new(Some(100), Some(100));
    g.nominal_return_pct = OptionalRange::new(Some(d("50")), Some(d("50")));
    let p = project_retirement(&inputs(g));
    let s = scenario(age(&p, RangeEnd::Low), Scenario::High);
    assert_eq!(s.balance, Figure::Undefined(Undefined::TooLarge));
}

// ---------------------------------------------------------------------------
// Property-style checks
// ---------------------------------------------------------------------------

#[test]
fn a_higher_return_never_projects_a_lower_balance() {
    let p = project_retirement(&inputs(full_goals()));
    for slot in &p.ages {
        let a = slot.projection.value().unwrap();
        let b = |s| *scenario(a, s).balance.value().unwrap();
        assert!(b(Scenario::Low) <= b(Scenario::Mid));
        assert!(b(Scenario::Mid) <= b(Scenario::High));
    }
    // Mid is the midpoint of the owner's ends: (4 + 8) / 2.
    assert_eq!(p.scenarios[1].1, Figure::Value(d("6")));
}

#[test]
fn income_scales_with_the_rate_and_the_drop() {
    for ret in ["-10", "0", "3", "7", "12"] {
        let mut g = full_goals();
        g.nominal_return_pct = OptionalRange::new(Some(d(ret)), Some(d(ret)));
        let p = project_retirement(&inputs(g));
        for slot in &p.ages {
            for s in &slot.projection.value().unwrap().scenarios {
                let balance = s.balance.value().unwrap().as_decimal();
                for inc in &s.incomes {
                    let w = *inc.annual_rate_pct.value().unwrap();
                    let gross = inc.at_balance.gross_nominal.value().unwrap().as_decimal();
                    let expect = (balance.max(Decimal::ZERO) * w / Decimal::from(1200)).round_dp(2);
                    assert!(
                        (gross - expect).abs() <= d("0.01"),
                        "{ret}%: {gross} vs {expect}"
                    );
                    for (drop, after) in MARKET_DROPS_PCT.iter().zip(&inc.after_drops) {
                        let keep = Decimal::ONE - Decimal::from(*drop) / Decimal::ONE_HUNDRED;
                        let got = after.gross_nominal.value().unwrap().as_decimal();
                        assert!((got - gross * keep).abs() <= d("0.01"), "{drop}%");
                        assert!(got <= gross);
                    }
                }
            }
        }
    }
}

#[test]
fn the_bridge_always_adds_up_to_the_balance() {
    for ret in ["-20", "0", "4", "9"] {
        let mut g = full_goals();
        g.nominal_return_pct = OptionalRange::new(Some(d(ret)), Some(d(ret)));
        let p = project_retirement(&inputs(g));
        for slot in &p.ages {
            for s in &slot.projection.value().unwrap().scenarios {
                let b = s.bridge.value().unwrap();
                let total = b.reachable + b.partly + b.locked + b.unknown + b.new_savings;
                let fv = *s.balance.value().unwrap();
                assert!((total - fv).abs() <= Money::from_minor(5), "{ret}%");
            }
        }
    }
}

#[test]
fn every_figure_missing_list_is_in_the_global_list() {
    let mut g = full_goals();
    g.inflation_pct = None;
    g.birth_year = None;
    let p = project_retirement(&inputs(g));
    for slot in &p.ages {
        let a = slot.projection.value().unwrap();
        for s in &a.scenarios {
            for f in [s.balance.missing(), s.bridge.missing()] {
                assert!(f.iter().all(|x| p.missing.contains(x)), "{f:?}");
            }
            for inc in &s.incomes {
                assert!(
                    inc.total_real
                        .missing()
                        .iter()
                        .all(|x| p.missing.contains(x))
                );
            }
        }
    }
}
