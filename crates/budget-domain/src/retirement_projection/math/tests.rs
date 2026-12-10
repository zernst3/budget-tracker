//! Hand-checked numbers for the projection arithmetic (`ORCH-NEW-PATH-TESTS-1`).
//!
//! Every expected value was worked out independently with 50-digit decimal
//! arithmetic and is compared after rounding to cents (or to 6 dp for
//! factors), so the tests pin the formulas, not `Decimal`'s last digit.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rust_decimal::Decimal;

use super::{
    annuity_factor, balance_after_withdrawals, checked_pow, future_value, growth_factor,
    inflation_factor, monthly_rate, monthly_withdrawal, saving_to_reach,
};

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

#[test]
fn monthly_compounding_at_6_percent_for_10_years() {
    let r = monthly_rate(d("6"));
    assert_eq!(r, d("0.005"));
    // (1.005)^120 = 1.819396734032313...
    assert_eq!(growth_factor(r, 120).unwrap().round_dp(6), d("1.819397"));
    // ((1.005)^120 - 1) / 0.005 = 163.879346806462...
    assert_eq!(annuity_factor(r, 120).unwrap().round_dp(6), d("163.879347"));
    // 100,000 · 1.8193967 + 1,000 · 163.8793468 = 345,819.02
    let fv = future_value(d("100000"), d("1000"), r, 120).unwrap();
    assert_eq!(fv.round_dp(2), d("345819.02"));
}

#[test]
fn zero_return_is_plain_addition() {
    assert_eq!(annuity_factor(Decimal::ZERO, 24), Some(d("24")));
    let fv = future_value(d("1000"), d("50"), Decimal::ZERO, 24).unwrap();
    assert_eq!(fv, d("2200"));
}

#[test]
fn the_annuity_solve_inverts_future_value() {
    let r = monthly_rate(d("6"));
    // (500,000 − 100,000 · 1.8193967) / 163.8793468 = 1,940.82 a month.
    let s = saving_to_reach(d("500000"), d("100000"), r, 120).unwrap();
    assert_eq!(s.round_dp(2), d("1940.82"));
    // Saving exactly that reaches the target.
    let fv = future_value(d("100000"), s, r, 120).unwrap();
    assert_eq!(fv.round_dp(2), d("500000.00"));
    // No months left: no answer rather than a division by zero.
    assert_eq!(saving_to_reach(d("500000"), d("100000"), r, 0), None);
    // Zero return: (T − B) / n.
    assert_eq!(
        saving_to_reach(d("2200"), d("1000"), Decimal::ZERO, 24),
        Some(d("50"))
    );
}

#[test]
fn the_deflator_at_3_percent_over_10_years() {
    // 1.03^10 = 1.343916379344...
    let f = inflation_factor(d("3"), 10).unwrap();
    assert_eq!(f.round_dp(6), d("1.343916"));
    // $10,000 in ten years is $7,440.94 of today's dollars.
    assert_eq!((d("10000") / f).round_dp(2), d("7440.94"));
    // Negative years deflate the other way.
    let back = inflation_factor(d("3"), -10).unwrap();
    assert_eq!((d("10000") * back).round_dp(2), d("7440.94"));
    assert_eq!(inflation_factor(d("3"), 0), Some(Decimal::ONE));
}

#[test]
fn a_monthly_withdrawal_is_a_twelfth_of_the_annual_share() {
    // 6% a year of $2,000,000 = $10,000 a month.
    assert_eq!(
        monthly_withdrawal(d("2000000"), d("6"))
            .unwrap()
            .round_dp(2),
        d("10000.00")
    );
    // A negative balance pays nothing, never a negative income.
    assert_eq!(monthly_withdrawal(d("-5"), d("6")).unwrap(), Decimal::ZERO);
}

#[test]
fn overflow_is_none_not_a_panic() {
    // 1.5^1000 does not fit in a Decimal.
    assert_eq!(checked_pow(d("1.5"), 1000), None);
    // A 50% return compounded monthly for 300 years.
    assert_eq!(growth_factor(monthly_rate(d("50")), 3600), None);
    assert_eq!(
        future_value(d("1"), d("1"), monthly_rate(d("50")), 3600),
        None
    );
}

#[test]
fn checked_pow_matches_repeated_multiplication() {
    let base = d("1.0041666666666666666666666667");
    for exp in [0_u32, 1, 2, 3, 7, 12, 13, 100, 157] {
        let mut slow = Decimal::ONE;
        for _ in 0..exp {
            slow *= base;
        }
        assert_eq!(
            checked_pow(base, exp).unwrap().round_dp(12),
            slow.round_dp(12),
            "exp {exp}"
        );
    }
}

/// Property-style: variable withdrawal never depletes the balance.
///
/// Each month multiplies the balance by `(1 + r)(1 − w/1200)`. Over every
/// withdrawal rate the goals form accepts (0–100% a year) and every return it
/// accepts (down to −50% a year), that factor is strictly positive, so no
/// number of months can take a positive balance to zero. The second loop runs
/// 60 years of it for realistic inputs (deeper grids underflow `Decimal`'s 28
/// digits, which is rounding, not depletion).
#[test]
fn variable_withdrawal_never_depletes_the_balance() {
    let mut w = Decimal::ZERO;
    while w <= d("100") {
        let mut ret = d("-50");
        while ret <= d("50") {
            let factor = (Decimal::ONE + monthly_rate(ret)) * (Decimal::ONE - monthly_rate(w));
            assert!(factor > Decimal::ZERO, "w {w}% return {ret}%");
            ret += d("2.5");
        }
        w += d("0.5");
    }

    let rates = ["0", "0.5", "3", "4", "5", "5.5", "6", "10", "25"];
    let returns = ["-20", "-5", "0", "3", "7", "12"];
    for w in rates {
        for ret in returns {
            let end =
                balance_after_withdrawals(d("1000000"), d(w), monthly_rate(d(ret)), 720).unwrap();
            assert!(end > Decimal::ZERO, "w {w}% return {ret}%: {end}");
        }
    }
}

#[test]
fn variable_withdrawal_tracks_the_balance() {
    // 6% a year with a 6% return: each month the balance grows 0.5% and
    // pays 0.5%, so it ends at 1.005 · 0.995 = 0.999975 of itself per month.
    let end = balance_after_withdrawals(d("100000"), d("6"), d("0.005"), 12).unwrap();
    let expected = d("100000") * checked_pow(d("0.999975"), 12).unwrap();
    assert_eq!(end.round_dp(2), expected.round_dp(2));
}
