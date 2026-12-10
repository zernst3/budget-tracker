//! Exhaustive reconcile tests — the `BUDGET-AI-1` firewall, mock-only
//! (`docs/AI_FEATURE_DESIGN.md §Phase 5`, `ORCH-NEW-PATH-TESTS-1`).
//!
//! Every arm of the exhaustive `reconcile_claim` match is exercised, including
//! the `CostBasisGain` verify path and its no-cost-basis `Unverified` path. The
//! canonical `base_snapshot()` is shared by the use-case tests so the ground
//! truth is one fixture, not several drifting ones.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use chrono::Utc;
use rust_decimal::Decimal;

use budget_domain::enums::AccountType;
use budget_domain::ids::{PositionId, UserId};
use budget_domain::money::Money;
use budget_domain::portfolio::{
    Claim, ClaimSubject, Confidence, NetWorth, PortfolioSnapshot, Position, PriceProvenance,
    PriceQuote, PricedPosition, Recommendation, ShareProvenance, Ticker, UnverifiedReason,
    ValidationOutcome,
};

use super::{MONEY_BAND, reconcile};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn ticker(s: &str) -> Ticker {
    Ticker::try_new(s).unwrap()
}

fn priced(
    sym: &str,
    shares: i64,
    price_cents: i64,
    cost_basis: Option<Money>,
    resolved: bool,
) -> PricedPosition {
    let now = Utc::now();
    let position = Position {
        id: PositionId::generate(),
        user_id: UserId::generate(),
        ticker: ticker(sym),
        account_label: "Brokerage".to_owned(),
        account_type: AccountType::Investment,
        shares: Decimal::new(shares, 0),
        cost_basis,
        drip_enabled: false,
        baseline_as_of: now,
        created_at: now,
        updated_at: now,
    };
    let (quote, market_value) = if resolved {
        (
            Some(PriceQuote {
                price: Money::from_minor(price_cents),
                provenance: PriceProvenance::Market {
                    source: "test".to_owned(),
                },
                as_of: now,
                daily_change: None,
                daily_change_pct: None,
            }),
            Some(Money::from_minor(shares * price_cents)),
        )
    } else {
        (None, None)
    };
    PricedPosition {
        position,
        quote,
        market_value,
        share_provenance: ShareProvenance::Uploaded,
    }
}

/// The canonical ground-truth snapshot (`§Phase 5` tests):
/// AAPL $180×10=$1800, NVDA $500×5=$2500, `total_invested` $4300, buffer $5000,
/// `total_cash` $6000, `net_worth.total` $10300.
fn base_snapshot() -> PortfolioSnapshot {
    PortfolioSnapshot {
        user_id: UserId::generate(),
        positions: vec![
            priced("AAPL", 10, 18_000, Some(Money::from_minor(150_000)), true),
            priced("NVDA", 5, 50_000, None, true),
        ],
        cash_balances: vec![],
        buffer_total: Money::from_minor(500_000),
        net_worth: NetWorth {
            total_cash: Money::from_minor(600_000),
            total_positions: Money::from_minor(430_000),
            liabilities: Money::ZERO,
            total: Money::from_minor(1_030_000),
        },
        total_invested: Money::from_minor(430_000),
        captured_at: Utc::now(),
        market_news: Vec::new(),
        goals: None,
        review_kind: budget_domain::portfolio::ReviewKind::Recommendations,
        news: Vec::new(),
    }
}

/// A `base_snapshot` whose AAPL quote went stale (`market_value: None`).
fn snapshot_with_stale_aapl() -> PortfolioSnapshot {
    let mut snap = base_snapshot();
    snap.positions[0] = priced("AAPL", 10, 18_000, Some(Money::from_minor(150_000)), false);
    snap
}

fn rec(claims: Vec<Claim>) -> Recommendation {
    Recommendation {
        title: "t".to_owned(),
        rationale: "r".to_owned(),
        confidence: Confidence::High,
        claims,
    }
}

fn position_claim(sym: &str, cents: i64, pct: Option<Decimal>) -> Claim {
    Claim {
        subject: ClaimSubject::Position {
            ticker: ticker(sym),
        },
        cited_value: Money::from_minor(cents),
        cited_percentage: pct,
    }
}

fn buffer_claim(cents: i64, pct: Option<Decimal>) -> Claim {
    Claim {
        subject: ClaimSubject::Buffer,
        cited_value: Money::from_minor(cents),
        cited_percentage: pct,
    }
}

fn net_worth_claim(cents: i64, pct: Option<Decimal>) -> Claim {
    Claim {
        subject: ClaimSubject::NetWorth,
        cited_value: Money::from_minor(cents),
        cited_percentage: pct,
    }
}

fn cost_basis_gain_claim(sym: &str, cents: i64, pct: Option<Decimal>) -> Claim {
    Claim {
        subject: ClaimSubject::CostBasisGain {
            ticker: ticker(sym),
        },
        cited_value: Money::from_minor(cents),
        cited_percentage: pct,
    }
}

fn single(claim: Claim) -> ValidationOutcome {
    reconcile(&rec(vec![claim]), &base_snapshot()).outcome
}

// ---------------------------------------------------------------------------
// Position arm
// ---------------------------------------------------------------------------

#[test]
fn position_exact_value_verifies() {
    assert_eq!(
        single(position_claim("AAPL", 180_000, None)),
        ValidationOutcome::Verified
    );
}

#[test]
fn position_within_one_cent_verifies() {
    // $1800.01 vs $1800.00 == within MONEY_BAND.
    assert_eq!(
        single(position_claim("AAPL", 180_001, None)),
        ValidationOutcome::Verified
    );
}

#[test]
fn position_two_cents_off_is_value_mismatch() {
    let out = single(position_claim("AAPL", 180_002, None));
    assert!(matches!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::ValueMismatch { .. })
    ));
}

#[test]
fn position_fifty_thousand_hallucination_is_value_mismatch() {
    let out = single(position_claim("AAPL", 5_000_000, None));
    assert_eq!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::ValueMismatch {
            cited: Money::from_minor(5_000_000),
            ground_truth: Money::from_minor(180_000),
        })
    );
}

#[test]
fn position_unknown_ticker_is_unknown_ticker() {
    assert_eq!(
        single(position_claim("TSLA", 100_000, None)),
        ValidationOutcome::Unverified(UnverifiedReason::UnknownTicker("TSLA".to_owned()))
    );
}

#[test]
fn position_missing_market_data_is_missing_market_data() {
    let out = reconcile(
        &rec(vec![position_claim("AAPL", 180_000, None)]),
        &snapshot_with_stale_aapl(),
    )
    .outcome;
    assert_eq!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::MissingMarketData("AAPL".to_owned()))
    );
}

#[test]
fn position_correct_ratio_verifies() {
    // AAPL $1800 / total_invested $4300 = 0.41860 (41.86%); 42% is 0.14 pp off.
    assert_eq!(
        single(position_claim("AAPL", 180_000, Some(Decimal::new(42, 2)))),
        ValidationOutcome::Verified
    );
}

#[test]
fn position_ratio_rounded_to_a_ten_point_bucket_no_longer_verifies() {
    // 40% against an actual 41.86% is 1.86 pp off. The old one-decimal rounding
    // of the RATIO accepted it (both sides became 0.4); the ±0.5 pp band does not.
    let out = single(position_claim("AAPL", 180_000, Some(Decimal::new(4, 1))));
    assert!(matches!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::PercentageMismatch { .. })
    ));
}

/// Two holdings in a $10,000 invested total: `first_cents` in AAPL and the
/// rest in NVDA, so AAPL's actual share is `first_cents / 1_000_000`.
fn two_holding_snapshot(first_cents: i64) -> PortfolioSnapshot {
    let total = 1_000_000;
    let mut snap = base_snapshot();
    snap.positions = vec![
        priced("AAPL", 1, first_cents, None, true),
        priced("NVDA", 1, total - first_cents, None, true),
    ];
    snap.total_invested = Money::from_minor(total);
    snap.net_worth.total_positions = Money::from_minor(total);
    snap
}

fn pct_outcome(first_cents: i64, cited_ratio: Decimal) -> ValidationOutcome {
    let snap = two_holding_snapshot(first_cents);
    let claim = position_claim("AAPL", first_cents, Some(cited_ratio));
    reconcile(&rec(vec![claim]), &snap).outcome
}

#[test]
fn twenty_five_percent_verifies_against_an_actual_25_point_2() {
    // Regression (owner report 2026-12-10): a correct "25% of portfolio" with an
    // actual 25.2% was shown as "unverified: data shows 30.0%".
    assert_eq!(
        pct_outcome(252_000, Decimal::new(25, 2)),
        ValidationOutcome::Verified
    );
}

#[test]
fn twenty_five_percent_does_not_verify_against_an_actual_26() {
    // 1 pp off is outside the ±0.5 pp band; the reported ground truth is the
    // real ratio (0.26), not a 10-point bucket.
    assert_eq!(
        pct_outcome(260_000, Decimal::new(25, 2)),
        ValidationOutcome::Unverified(UnverifiedReason::PercentageMismatch {
            cited: Decimal::new(25, 2),
            ground_truth: Decimal::new(2600, 4),
        })
    );
}

#[test]
fn the_percent_band_is_half_a_point_inclusive() {
    // 25.5% actual vs a cited 25%: exactly 0.5 pp, inside the band.
    assert_eq!(
        pct_outcome(255_000, Decimal::new(25, 2)),
        ValidationOutcome::Verified
    );
    // 24.49% actual vs a cited 25%: 0.51 pp, outside it.
    assert!(matches!(
        pct_outcome(244_900, Decimal::new(25, 2)),
        ValidationOutcome::Unverified(UnverifiedReason::PercentageMismatch { .. })
    ));
}

#[test]
fn position_wrong_ratio_is_percentage_mismatch() {
    // Cite 0.9 vs ground 0.4.
    let out = single(position_claim("AAPL", 180_000, Some(Decimal::new(9, 1))));
    assert!(matches!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::PercentageMismatch { .. })
    ));
}

// ---------------------------------------------------------------------------
// Buffer arm
// ---------------------------------------------------------------------------

#[test]
fn buffer_exact_verifies() {
    assert_eq!(
        single(buffer_claim(500_000, None)),
        ValidationOutcome::Verified
    );
}

#[test]
fn buffer_within_band_verifies() {
    assert_eq!(
        single(buffer_claim(499_999, None)),
        ValidationOutcome::Verified
    );
}

#[test]
fn buffer_wrong_figure_is_value_mismatch() {
    let out = single(buffer_claim(300_000, None));
    assert_eq!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::ValueMismatch {
            cited: Money::from_minor(300_000),
            ground_truth: Money::from_minor(500_000),
        })
    );
}

#[test]
fn buffer_with_percentage_is_malformed_claim() {
    let out = single(buffer_claim(500_000, Some(Decimal::new(1, 1))));
    assert!(matches!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::MalformedClaim(_))
    ));
}

// ---------------------------------------------------------------------------
// NetWorth arm
// ---------------------------------------------------------------------------

#[test]
fn net_worth_exact_verifies() {
    assert_eq!(
        single(net_worth_claim(1_030_000, None)),
        ValidationOutcome::Verified
    );
}

#[test]
fn net_worth_wrong_is_value_mismatch() {
    let out = single(net_worth_claim(999_999, None));
    assert!(matches!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::ValueMismatch { .. })
    ));
}

#[test]
fn net_worth_with_percentage_is_malformed_claim() {
    let out = single(net_worth_claim(1_030_000, Some(Decimal::new(1, 1))));
    assert!(matches!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::MalformedClaim(_))
    ));
}

// ---------------------------------------------------------------------------
// CostBasisGain arm (added 2026-06-11)
// ---------------------------------------------------------------------------

#[test]
fn cost_basis_gain_exact_verifies() {
    // AAPL market_value $1800 - cost_basis $1500 = $300 gain.
    assert_eq!(
        single(cost_basis_gain_claim("AAPL", 30_000, None)),
        ValidationOutcome::Verified
    );
}

#[test]
fn cost_basis_gain_wrong_is_value_mismatch() {
    let out = single(cost_basis_gain_claim("AAPL", 99_999, None));
    assert_eq!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::ValueMismatch {
            cited: Money::from_minor(99_999),
            ground_truth: Money::from_minor(30_000),
        })
    );
}

#[test]
fn cost_basis_gain_no_cost_basis_is_missing_market_data() {
    // NVDA has cost_basis None -> the gain is uncomputable -> MissingMarketData
    // (the documented decision reuses this reason, carrying the ticker).
    assert_eq!(
        single(cost_basis_gain_claim("NVDA", 10_000, None)),
        ValidationOutcome::Unverified(UnverifiedReason::MissingMarketData("NVDA".to_owned()))
    );
}

#[test]
fn cost_basis_gain_unknown_ticker_is_unknown_ticker() {
    assert_eq!(
        single(cost_basis_gain_claim("TSLA", 10_000, None)),
        ValidationOutcome::Unverified(UnverifiedReason::UnknownTicker("TSLA".to_owned()))
    );
}

#[test]
fn cost_basis_gain_missing_market_data_when_quote_stale() {
    let out = reconcile(
        &rec(vec![cost_basis_gain_claim("AAPL", 30_000, None)]),
        &snapshot_with_stale_aapl(),
    )
    .outcome;
    assert_eq!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::MissingMarketData("AAPL".to_owned()))
    );
}

#[test]
fn cost_basis_gain_with_percentage_is_malformed_claim() {
    // Percentage is Position-only; on CostBasisGain it is malformed (first guard).
    let out = single(cost_basis_gain_claim(
        "AAPL",
        30_000,
        Some(Decimal::new(1, 1)),
    ));
    assert!(matches!(
        out,
        ValidationOutcome::Unverified(UnverifiedReason::MalformedClaim(_))
    ));
}

// ---------------------------------------------------------------------------
// Multi-claim aggregation + vacuous
// ---------------------------------------------------------------------------

#[test]
fn any_unverified_claim_makes_the_recommendation_unverified() {
    let result = reconcile(
        &rec(vec![
            position_claim("AAPL", 180_000, None), // verified
            buffer_claim(300_000, None),           // mismatch
        ]),
        &base_snapshot(),
    );
    assert!(matches!(
        result.outcome,
        ValidationOutcome::Unverified(UnverifiedReason::ValueMismatch { .. })
    ));
    assert_eq!(result.per_claim.len(), 2);
    assert_eq!(result.per_claim[0].1, ValidationOutcome::Verified);
    assert!(matches!(
        result.per_claim[1].1,
        ValidationOutcome::Unverified(_)
    ));
}

#[test]
fn all_three_arms_verified_makes_the_recommendation_verified() {
    let result = reconcile(
        &rec(vec![
            position_claim("AAPL", 180_000, None),
            buffer_claim(500_000, None),
            net_worth_claim(1_030_000, None),
        ]),
        &base_snapshot(),
    );
    assert_eq!(result.outcome, ValidationOutcome::Verified);
    assert_eq!(result.per_claim.len(), 3);
    assert!(
        result
            .per_claim
            .iter()
            .all(|(_, o)| *o == ValidationOutcome::Verified)
    );
}

#[test]
fn zero_claim_recommendation_is_vacuously_verified() {
    let result = reconcile(&rec(vec![]), &base_snapshot());
    assert_eq!(result.outcome, ValidationOutcome::Verified);
    assert!(result.per_claim.is_empty());
}

#[test]
fn money_band_is_exactly_one_cent() {
    // Pin the firewall tolerance: the band is $0.01 exactly.
    assert_eq!(MONEY_BAND, Money::from_minor(1));
}

// ---------------------------------------------------------------------------
// `[fig:ID]` citations (stage 4): an id must name a figure the app computed.
// ---------------------------------------------------------------------------

fn snapshot_with_figure(id: &str) -> PortfolioSnapshot {
    use budget_domain::review_goals::{FigureUnit, ReviewFigure, ReviewGoals};
    let mut snap = base_snapshot();
    snap.goals = Some(ReviewGoals {
        base_year: Some(2026),
        retirement_ages: vec![55],
        after_tax: false,
        figures: vec![ReviewFigure {
            id: id.to_owned(),
            label: "Investment balance at 55, mid return".to_owned(),
            value: Decimal::from(346_000),
            unit: FigureUnit::Dollars,
        }],
        not_computed: vec![],
        access: vec![],
        estimated_accounts: vec![],
        not_investment_accounts: vec![],
        accounts_without_value: vec![],
        other_income: vec![],
    });
    snap
}

fn rec_saying(rationale: &str, claims: Vec<Claim>) -> Recommendation {
    Recommendation {
        rationale: rationale.to_owned(),
        ..rec(claims)
    }
}

#[test]
fn a_known_figure_tag_verifies() {
    let snap = snapshot_with_figure("balance_55_mid");
    let r = rec_saying("You would have about [fig:balance_55_mid] at 55.", vec![]);
    assert_eq!(reconcile(&r, &snap).outcome, ValidationOutcome::Verified);
}

#[test]
fn an_unknown_figure_tag_is_unverified() {
    let snap = snapshot_with_figure("balance_55_mid");
    let r = rec_saying("You would have [fig:balance_60_mid].", vec![]);
    assert_eq!(
        reconcile(&r, &snap).outcome,
        ValidationOutcome::Unverified(UnverifiedReason::MalformedClaim(
            "cites [fig:balance_60_mid], a figure the app did not compute".to_owned()
        ))
    );
}

#[test]
fn a_figure_tag_in_the_title_is_checked_too() {
    let snap = snapshot_with_figure("balance_55_mid");
    let mut r = rec_saying("ok", vec![]);
    r.title = "Short by [fig:gap_55_mid_max]".to_owned();
    assert!(matches!(
        reconcile(&r, &snap).outcome,
        ValidationOutcome::Unverified(UnverifiedReason::MalformedClaim(_))
    ));
}

#[test]
fn with_no_goals_every_figure_tag_is_unverified() {
    let r = rec_saying("[fig:balance_55_mid]", vec![]);
    assert!(matches!(
        reconcile(&r, &base_snapshot()).outcome,
        ValidationOutcome::Unverified(UnverifiedReason::MalformedClaim(_))
    ));
}

#[test]
fn a_failing_claim_keeps_its_own_reason_over_a_bad_tag() {
    let snap = snapshot_with_figure("balance_55_mid");
    let r = rec_saying("[fig:nope]", vec![buffer_claim(1, None)]);
    assert!(matches!(
        reconcile(&r, &snap).outcome,
        ValidationOutcome::Unverified(UnverifiedReason::ValueMismatch { .. })
    ));
}
