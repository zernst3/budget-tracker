//! The goals block of the review prompt (stage 4, `ORCH-NEW-PATH-TESTS-1`).

#![allow(clippy::unwrap_used)]

use rust_decimal::Decimal;

use budget_domain::money::Money;
use budget_domain::retirement::InvestmentAccountKind;
use budget_domain::retirement_projection::{
    Access, AccountAccessAtAge, OtherIncomeLine, OtherIncomeSource, OtherIncomeStatus,
    ReachableBecause,
};
use budget_domain::review_goals::{
    AccessAtAge, FigureUnit, NotComputed, ReviewFigure, ReviewGoals,
};

use super::*;

fn goals() -> ReviewGoals {
    ReviewGoals {
        base_year: Some(2026),
        retirement_ages: vec![50, 55],
        after_tax: true,
        figures: vec![
            ReviewFigure {
                id: "balance_55_mid".to_owned(),
                label: "Investment balance at 55, mid return (that year's $)".to_owned(),
                value: Decimal::from(1_234_000),
                unit: FigureUnit::Dollars,
            },
            ReviewFigure {
                id: "withdrawal_low".to_owned(),
                label: "Withdrawal, low end".to_owned(),
                value: Decimal::from(5),
                unit: FigureUnit::Percent,
            },
        ],
        not_computed: vec![NotComputed {
            label: "Year the target is reached (mid return)".to_owned(),
            reason: "not within 60 years at today's savings".to_owned(),
        }],
        access: vec![AccessAtAge {
            age: 50,
            account: AccountAccessAtAge {
                label: "Brokerage".to_owned(),
                kind: Some(InvestmentAccountKind::Taxable),
                access: Access::Reachable(ReachableBecause::Taxable),
            },
        }],
        estimated_accounts: vec!["Fidelity 401k".to_owned()],
        not_investment_accounts: vec![],
        accounts_without_value: vec![],
        other_income: vec![OtherIncomeLine {
            source: OtherIncomeSource::SocialSecurity,
            status: OtherIncomeStatus::Counted(Money::from_major(1500)),
        }],
    }
}

fn rendered(g: &ReviewGoals) -> String {
    let mut p = String::new();
    render_goals(&mut p, g);
    p
}

#[test]
fn the_questions_name_the_ages_computed() {
    assert_eq!(
        question_titles(&goals()),
        vec![
            "Today's market and your goals",
            "On track to retire at 50?",
            "On track to retire at 55?",
            "Biggest risk",
            "Top 3 levers",
            "Missing or estimated data",
        ]
    );
    let mut none = goals();
    none.retirement_ages.clear();
    assert_eq!(question_titles(&none)[1], "On track to retire?");
    assert_eq!(question_titles(&none).len(), 5);
}

#[test]
fn figures_are_listed_by_id_with_their_rounded_value() {
    let p = rendered(&goals());
    assert!(p.contains(
        "[fig:balance_55_mid] Investment balance at 55, mid return (that year's $) = ≈$1,234,000"
    ));
    assert!(p.contains("[fig:withdrawal_low] Withdrawal, low end = 5%"));
    assert!(p.contains("never write the number yourself"));
}

#[test]
fn the_withdrawal_approach_and_buckets_are_stated() {
    let p = rendered(&goals());
    assert!(p.contains("variable percentage of whatever the balance is at the time"));
    assert!(p.contains("NOT the 4% rule"));
    assert!(p.contains("is the emergency fund"));
    assert!(p.contains("sinking fund for a planned purchase"));
    assert!(p.contains("best estimates for the overall picture, not predictions"));
}

#[test]
fn gaps_access_income_and_estimates_are_listed() {
    let p = rendered(&goals());
    assert!(p.contains("Year the target is reached (mid return): not within 60 years"));
    assert!(p.contains("at 50: Brokerage (Taxable brokerage): Reachable (taxable)"));
    assert!(p.contains("Social Security: counted, 1500 a month"));
    assert!(p.contains("Fidelity 401k"));
    assert!(p.contains("Income figures are after the tax rate entered"));
}

#[test]
fn with_no_tax_rate_the_figures_are_called_pre_tax() {
    let mut g = goals();
    g.after_tax = false;
    assert!(rendered(&g).contains("BEFORE tax: no retirement tax rate was entered"));
}

#[test]
fn the_questions_come_last_and_in_order() {
    let p = rendered(&goals());
    let q = p.find("=== ANSWER THESE QUESTIONS ===").unwrap();
    assert!(q > p.find("-- figures").unwrap());
    let summary = p.find("1. \"Today's market and your goals\"").unwrap();
    let a50 = p.find("2. \"On track to retire at 50?\"").unwrap();
    let a55 = p.find("3. \"On track to retire at 55?\"").unwrap();
    let last = p.find("6. \"Missing or estimated data\"").unwrap();
    assert!(q < summary && summary < a50 && a50 < a55 && a55 < last);
}

#[test]
fn the_same_goals_render_the_same_text() {
    assert_eq!(rendered(&goals()), rendered(&goals()));
}

#[test]
fn the_review_opens_with_a_summary_grounded_in_cited_news() {
    let p = rendered(&goals());
    let summary = p.find("1. \"Today's market and your goals\"").unwrap();
    assert!(summary < p.find("2. \"On track to retire at 50?\"").unwrap());
    assert!(p.contains("ONLY from the news items"));
    assert!(p.contains("no news was found"));
    assert!(p.contains("[fig:ID]"));
}
