//! The arithmetic behind the retirement projections, in exact [`Decimal`]
//! (`ARCH-EXACT-DECIMALS-1`, `BUDGET-MONEY-1`).
//!
//! Every function is total over its inputs and returns `None` instead of
//! panicking when a value would not fit in a `Decimal` (about 7.9 × 10²⁸).
//! The threat this guards against is concrete: `Decimal`'s `*` operator panics
//! on overflow, and owner-entered values the goals form accepts (a 50% return
//! over a long horizon) can overflow it. `None` becomes a "too large to
//! compute" figure, never a crash and never a made-up number.
//!
//! ## Formulas
//!
//! With `r` the MONTHLY rate (annual % ÷ 100 ÷ 12, i.e. monthly compounding
//! at the nominal annual rate) and `n` a number of months:
//!
//! - growth factor `g = (1 + r)ⁿ`;
//! - annuity factor `a = (g − 1) / r` (`a = n` when `r = 0`): what saving 1 at
//!   the END of each month for `n` months grows to;
//! - future value `FV = B·g + S·a` for a balance `B` and a monthly saving `S`;
//! - the saving that reaches a target `T` in `n` months:
//!   `S = (T − B·g) / a`;
//! - the inflation factor over `y` whole years at `i`% a year:
//!   `(1 + i/100)^y` (`y` may be negative: `1 / (1 + i/100)^|y|`).

use rust_decimal::Decimal;

/// `annual_pct` as a monthly ratio: `annual_pct / 100 / 12`.
#[must_use]
pub fn monthly_rate(annual_pct: Decimal) -> Decimal {
    annual_pct / Decimal::from(1200)
}

/// `pct` as a ratio: `pct / 100`.
#[must_use]
pub fn ratio(pct: Decimal) -> Decimal {
    pct / Decimal::ONE_HUNDRED
}

/// `base^exp` by repeated squaring; `None` on overflow.
#[must_use]
pub fn checked_pow(base: Decimal, exp: u32) -> Option<Decimal> {
    let mut result = Decimal::ONE;
    let mut square = base;
    let mut e = exp;
    while e > 0 {
        if e & 1 == 1 {
            result = result.checked_mul(square)?;
        }
        e >>= 1;
        if e > 0 {
            square = square.checked_mul(square)?;
        }
    }
    Some(result)
}

/// `(1 + r)^n`; `None` on overflow.
#[must_use]
pub fn growth_factor(monthly_rate: Decimal, months: u32) -> Option<Decimal> {
    checked_pow(Decimal::ONE.checked_add(monthly_rate)?, months)
}

/// `((1 + r)^n − 1) / r`, or `n` when `r = 0`; `None` on overflow.
#[must_use]
pub fn annuity_factor(monthly_rate: Decimal, months: u32) -> Option<Decimal> {
    if monthly_rate.is_zero() {
        return Some(Decimal::from(months));
    }
    let g = growth_factor(monthly_rate, months)?;
    (g - Decimal::ONE).checked_div(monthly_rate)
}

/// `B·(1 + r)^n + S·a`: the balance after `n` months of compounding with `S`
/// added at the end of every month. `None` on overflow.
#[must_use]
pub fn future_value(
    balance: Decimal,
    monthly_saving: Decimal,
    monthly_rate: Decimal,
    months: u32,
) -> Option<Decimal> {
    let grown = balance.checked_mul(growth_factor(monthly_rate, months)?)?;
    let saved = monthly_saving.checked_mul(annuity_factor(monthly_rate, months)?)?;
    grown.checked_add(saved)
}

/// The monthly saving `S` that takes `balance` to `target` in `months`:
/// `S = (T − B·g) / a`. Negative when the balance alone overshoots. `None`
/// when `months == 0` (no time to save) or on overflow.
#[must_use]
pub fn saving_to_reach(
    target: Decimal,
    balance: Decimal,
    monthly_rate: Decimal,
    months: u32,
) -> Option<Decimal> {
    if months == 0 {
        return None;
    }
    let grown = balance.checked_mul(growth_factor(monthly_rate, months)?)?;
    let a = annuity_factor(monthly_rate, months)?;
    target.checked_sub(grown)?.checked_div(a)
}

/// `(1 + i/100)^years`, for a negative `years` too. `None` on overflow or when
/// `1 + i/100` is not positive.
#[must_use]
pub fn inflation_factor(inflation_pct: Decimal, years: i32) -> Option<Decimal> {
    let base = Decimal::ONE.checked_add(ratio(inflation_pct))?;
    if base <= Decimal::ZERO {
        return None;
    }
    let factor = checked_pow(base, years.unsigned_abs())?;
    if years >= 0 {
        Some(factor)
    } else {
        Decimal::ONE.checked_div(factor)
    }
}

/// A variable-percentage withdrawal for one month: `max(B, 0) · w / 100 / 12`.
/// A negative projected balance yields no income, never a negative one.
#[must_use]
pub fn monthly_withdrawal(balance: Decimal, annual_rate_pct: Decimal) -> Option<Decimal> {
    balance
        .max(Decimal::ZERO)
        .checked_mul(monthly_rate(annual_rate_pct))
}

/// The balance after `months` of the owner's withdrawal strategy: each month
/// grows by `r`, then pays out `w/12` % of what is there. Because each
/// payment is a share of the balance (at most 100% / 12 ≈ 8.3% a month), a
/// positive balance stays positive: variable withdrawal never depletes it.
/// `None` on overflow.
#[must_use]
pub fn balance_after_withdrawals(
    balance: Decimal,
    annual_rate_pct: Decimal,
    monthly_return: Decimal,
    months: u32,
) -> Option<Decimal> {
    let keep = Decimal::ONE.checked_sub(monthly_rate(annual_rate_pct))?;
    let mut b = balance;
    for _ in 0..months {
        b = b
            .checked_mul(Decimal::ONE.checked_add(monthly_return)?)?
            .checked_mul(keep)?;
    }
    Some(b)
}

#[cfg(test)]
mod tests;
