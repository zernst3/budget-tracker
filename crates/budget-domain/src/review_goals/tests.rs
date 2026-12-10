//! Review goals (`ORCH-NEW-PATH-TESTS-1`): the figures picked, their rounding,
//! the not-computed paths, and determinism.
//!
//! The fixture is made up and matches the stage 3 projection tests: $100,000
//! across four accounts, $1,000 a month of savings, returns 4–8% (mid 6%),
//! born 1986, retiring at 50–55, today January 2026. The projection's own
//! figures are checked in `retirement_projection/tests.rs`. These tests check
//! the selection and rounding only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;

use super::*;
use crate::account_snapshot::AccountValueBasis;
use crate::ids::UserId;
use crate::retirement::{InvestmentAccountKind, OptionalRange, RetirementGoals};
use crate::retirement_projection::{
    AccountBalance, AccountProfileState, MonthlySavings, ProjectionInputs, project_retirement,
};
use crate::trailing_cash_flow::{TrailingWindow, YearMonth};

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn m(s: &str) -> Money {
    Money::from_decimal(d(s))
}

fn day(y: i32, mo: u32, dd: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, mo, dd).unwrap()
}

fn account(label: &str, value: &str, kind: InvestmentAccountKind) -> AccountBalance {
    AccountBalance {
        label: label.to_owned(),
        value: m(value),
        basis: AccountValueBasis::Reported,
        profile: AccountProfileState::Profile {
            kind: Some(kind),
            access_age: Some(d("59.5")),
            rule_of_55_eligible: Some(true),
        },
    }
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

fn projection(goals: RetirementGoals) -> RetirementProjection {
    project_retirement(&ProjectionInputs {
        goals,
        accounts: vec![
            account("Brokerage", "40000", InvestmentAccountKind::Taxable),
            account("Work 401k", "30000", InvestmentAccountKind::Traditional401k),
            account("Roth", "20000", InvestmentAccountKind::RothIra),
            account("Old IRA", "10000", InvestmentAccountKind::TraditionalIra),
        ],
        balances_as_of: Some(day(2026, 1, 14)),
        savings: Some(MonthlySavings {
            amount: m("1000"),
            months_observed: 12,
        }),
        today: day(2026, 1, 15),
    })
}

fn cash_flow() -> LedgerCashFlow {
    LedgerCashFlow {
        window: TrailingWindow {
            first: YearMonth {
                year: 2025,
                month: 1,
            },
            last: YearMonth {
                year: 2025,
                month: 12,
            },
        },
        months_observed: 12,
        total_income: m("60000"),
        total_spending: m("48000"),
        avg_monthly_income: Some(m("5000")),
        avg_monthly_spending: Some(m("4000")),
        savings_rate: Some(d("0.2")),
    }
}

fn goals_with(p: &RetirementProjection, cf: Option<&LedgerCashFlow>) -> ReviewGoals {
    review_goals(
        p,
        ReviewGoalsInputs {
            cash_flow: cf,
            buffer_total: m("6000"),
            not_investment_accounts: &["Checking".to_owned()],
            accounts_without_value: &[],
        },
    )
}

fn value(g: &ReviewGoals, id: &str) -> Decimal {
    g.figure(id)
        .unwrap_or_else(|| panic!("no figure {id}"))
        .value
}

#[test]
fn ids_are_unique_and_every_figure_is_rounded_for_its_unit() {
    let cf = cash_flow();
    let g = goals_with(&projection(full_goals()), Some(&cf));
    let mut ids: Vec<&str> = g.figures.iter().map(|f| f.id.as_str()).collect();
    let n = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), n, "duplicate figure ids");
    for f in &g.figures {
        let step = match f.unit {
            FigureUnit::Dollars => d("1000"),
            FigureUnit::DollarsPerMonth => d("10"),
            FigureUnit::Months | FigureUnit::Percent => d("0.1"),
            FigureUnit::Year => d("1"),
        };
        assert!(
            (f.value % step).is_zero(),
            "{} = {} is not a multiple of {step}",
            f.id,
            f.value
        );
    }
}

#[test]
fn the_overall_picture_figures_are_there() {
    let cf = cash_flow();
    let g = goals_with(&projection(full_goals()), Some(&cf));
    // $100k at 6%/yr with $1,000 a month for 120 months = $345,819.02
    // (hand-checked in the stage 3 tests) → $346,000.
    assert_eq!(value(&g, "balance_50_mid"), d("346000"));
    assert_eq!(value(&g, "balance_now"), d("100000"));
    assert_eq!(value(&g, "retire_50_year"), d("2036"));
    assert_eq!(value(&g, "retire_55_year"), d("2041"));
    assert_eq!(value(&g, "return_mid"), d("6"));
    assert_eq!(value(&g, "withdrawal_low"), d("5"));
    assert_eq!(value(&g, "spending_high"), d("10000"));
    assert_eq!(value(&g, "savings_month"), d("1000"));
    assert_eq!(value(&g, "savings_rate"), d("20"));
    // $6,000 buffer over $4,000 a month of spending.
    assert_eq!(value(&g, "buffer_months"), d("1.5"));
    for id in [
        "balance_55_low",
        "balance_55_high",
        "income_50_mid_wlow",
        "income_55_mid_whigh",
        "income_55_mid_wlow_drop30",
        "gap_50_mid_min",
        "gap_55_mid_max",
        "extra_saving_50_mid_max",
        "bridge_50_mid_reachable",
        "bridge_55_mid_locked",
        "target_min",
        "target_max",
    ] {
        assert!(g.figure(id).is_some(), "missing {id}");
    }
    assert!(value(&g, "target_min") <= value(&g, "target_max"));
    assert!(g.after_tax);
    assert_eq!(g.base_year, Some(2026));
    assert_eq!(g.not_investment_accounts, vec!["Checking".to_owned()]);
}

#[test]
fn each_account_is_listed_at_each_age() {
    let g = goals_with(&projection(full_goals()), None);
    assert_eq!(g.access.len(), 8);
    assert!(
        g.access
            .iter()
            .any(|a| a.age == 55 && a.account.label == "Work 401k")
    );
}

#[test]
fn empty_goals_give_reasons_never_stand_in_numbers() {
    let empty = RetirementGoals::empty(UserId::generate(), Utc::now());
    let g = goals_with(&projection(empty), None);
    // Only what is known without goals: today's balance.
    let ids: Vec<&str> = g.figures.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, vec!["balance_now"]);
    assert!(
        g.not_computed
            .iter()
            .any(|n| n.reason.starts_with("needs:"))
    );
    assert!(
        g.not_computed
            .iter()
            .any(|n| n.reason == "the ledger has no complete months yet")
    );
    assert!(!g.after_tax);
}

#[test]
fn no_spending_means_no_buffer_coverage() {
    let mut cf = cash_flow();
    cf.avg_monthly_spending = Some(Money::from_major(0));
    let g = goals_with(&projection(full_goals()), Some(&cf));
    assert!(g.figure("buffer_months").is_none());
}

#[test]
fn the_same_inputs_give_the_same_figures() {
    let cf = cash_flow();
    let p = projection(full_goals());
    assert_eq!(goals_with(&p, Some(&cf)), goals_with(&p, Some(&cf)));
}

#[test]
fn rounding_takes_halves_away_from_zero() {
    assert_eq!(round_to(d("1500"), d("1000")), d("2000"));
    assert_eq!(round_to(d("-1500"), d("1000")), d("-2000"));
    assert_eq!(round_to(d("1499.99"), d("1000")), d("1000"));
    assert_eq!(round_to(d("1234.5"), d("10")), d("1230"));
    assert_eq!(round_to(d("7"), Decimal::ZERO), d("7"));
}

#[test]
fn figure_tags_split_out_in_order() {
    assert_eq!(
        split_figure_tags(
            "At 55 you would have [fig:balance_55_mid], about [fig:gap_55_mid_max] short."
        ),
        vec![
            TextPart::Text("At 55 you would have "),
            TextPart::Figure("balance_55_mid"),
            TextPart::Text(", about "),
            TextPart::Figure("gap_55_mid_max"),
            TextPart::Text(" short."),
        ]
    );
    assert_eq!(
        split_figure_tags("[fig:a][fig:b]"),
        vec![TextPart::Figure("a"), TextPart::Figure("b")]
    );
}

#[test]
fn malformed_tags_stay_plain_text() {
    for text in [
        "[fig:]",
        "[fig:Balance]",
        "[fig:open",
        "[fig:a b]",
        "no tags",
        "",
    ] {
        assert!(
            split_figure_tags(text)
                .iter()
                .all(|p| matches!(p, TextPart::Text(_))),
            "{text}"
        );
    }
    assert_eq!(split_figure_tags("[fig:x"), vec![TextPart::Text("[fig:x")]);
}

#[test]
fn figures_display_as_the_owner_reads_them() {
    let f = |value: &str, unit| ReviewFigure {
        id: "x".to_owned(),
        label: String::new(),
        value: d(value),
        unit,
    };
    assert_eq!(f("346000", FigureUnit::Dollars).display(), "≈$346,000");
    assert_eq!(f("-12000", FigureUnit::Dollars).display(), "≈-$12,000");
    assert_eq!(f("0", FigureUnit::Dollars).display(), "≈$0");
    assert_eq!(
        f("2670", FigureUnit::DollarsPerMonth).display(),
        "≈$2,670 a month"
    );
    assert_eq!(f("1234567", FigureUnit::Dollars).display(), "≈$1,234,567");
    assert_eq!(f("1.5", FigureUnit::Months).display(), "1.5 months");
    assert_eq!(f("6", FigureUnit::Percent).display(), "6%");
    assert_eq!(f("2036", FigureUnit::Year).display(), "2036");
}

#[test]
fn the_computed_ages_are_listed_low_first() {
    let g = goals_with(&projection(full_goals()), None);
    assert_eq!(g.retirement_ages, vec![50, 55]);
    let empty = RetirementGoals::empty(UserId::generate(), Utc::now());
    assert!(
        goals_with(&projection(empty), None)
            .retirement_ages
            .is_empty()
    );
}
