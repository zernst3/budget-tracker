//! The per-age, per-scenario computations behind [`super::project_retirement`].

use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;

use super::bridge::{Access, AccountProfileState, access_at};
use super::figure::{Figure, Undefined};
use super::math::{
    annuity_factor, future_value, growth_factor, inflation_factor, monthly_rate,
    monthly_withdrawal, ratio, saving_to_reach,
};
use crate::money::Money;

use super::types::{
    AccountAccessAtAge, AgeProjection, BridgeSplit, GapToTarget, IncomeAtRate, IncomeLevels,
    ScenarioAtAge, TargetBalance, TargetReached,
};
use super::{
    AccountBalance, BOTH_ENDS, Context, MARKET_DROPS_PCT, RangeEnd, Scenario,
    YEARS_TO_TARGET_HORIZON, money, months_until, pick, target_pairs, too_large,
};

pub(super) fn age_projection(ctx: &Context<'_>, age: i32) -> AgeProjection {
    let year = ctx.birth_year.clone().map(|b| b + age);
    let months = year.clone().map(|y| months_until(ctx.today, y));
    // Year-Y dollars per base-year dollar.
    let inflate = ctx
        .inflation
        .clone()
        .zip(ctx.base_year.clone())
        .zip(year.clone())
        .and_then(|((i, base), y)| too_large(inflation_factor(i, y - base)));

    let targets: Vec<TargetBalance> = target_pairs()
        .map(|(s, w)| target_balance(ctx, s, w, &inflate))
        .collect();
    let access: Vec<AccountAccessAtAge> = ctx
        .accounts
        .iter()
        .map(|a| AccountAccessAtAge {
            label: a.label.clone(),
            kind: match a.profile {
                AccountProfileState::Profile { kind, .. } => kind,
                _ => None,
            },
            access: access_at(a.profile, age),
        })
        .collect();
    let at_age = AtAge {
        months: &months,
        inflate: &inflate,
        targets: &targets,
        access: &access,
    };
    let scenarios = ctx
        .returns
        .iter()
        .map(|(scenario, ret)| scenario_at_age(ctx, *scenario, ret, &at_age))
        .collect();

    AgeProjection {
        age,
        retirement_year: year,
        months_until: months,
        targets,
        scenarios,
        access,
    }
}

/// The base-year monthly amount the portfolio must pay before tax: the
/// spending target grossed up by the tax rate when one is entered.
fn gross_spending(ctx: &Context<'_>, spending: RangeEnd) -> Figure<Decimal> {
    let s = pick(&ctx.spending, spending);
    match ctx.tax.value() {
        Some(&t) => s.and_then(|s| {
            let keep = Decimal::ONE - ratio(t);
            if keep <= Decimal::ZERO {
                Figure::Undefined(Undefined::FullTaxRate)
            } else {
                too_large(s.checked_div(keep))
            }
        }),
        None => s,
    }
}

/// `gross spending × 12 / (w / 100)`, base-year dollars.
fn target_real(ctx: &Context<'_>, spending: RangeEnd, rate: RangeEnd) -> Figure<Decimal> {
    gross_spending(ctx, spending)
        .zip(pick(&ctx.rates, rate))
        .and_then(|(s, w)| {
            if w <= Decimal::ZERO {
                return Figure::Undefined(Undefined::ZeroWithdrawalRate);
            }
            too_large(
                s.checked_mul(Decimal::from(12))
                    .and_then(|annual| annual.checked_div(ratio(w))),
            )
        })
}

fn target_balance(
    ctx: &Context<'_>,
    spending: RangeEnd,
    rate: RangeEnd,
    inflate: &Figure<Decimal>,
) -> TargetBalance {
    let real = target_real(ctx, spending, rate);
    let nominal = real
        .clone()
        .zip(inflate.clone())
        .and_then(|(t, f)| too_large(t.checked_mul(f)));
    TargetBalance {
        spending,
        rate,
        real: real.map(money),
        nominal: nominal.map(money),
        grossed_up_for_tax: ctx.tax.value().is_some(),
    }
}

/// What every scenario at one age shares.
struct AtAge<'a> {
    months: &'a Figure<u32>,
    inflate: &'a Figure<Decimal>,
    targets: &'a [TargetBalance],
    access: &'a [AccountAccessAtAge],
}

fn scenario_at_age(
    ctx: &Context<'_>,
    scenario: Scenario,
    annual_return: &Figure<Decimal>,
    at_age: &AtAge<'_>,
) -> ScenarioAtAge {
    let AtAge {
        months,
        inflate,
        targets,
        access,
    } = *at_age;
    let r = annual_return.clone().map(monthly_rate);
    let inputs = ctx
        .balance
        .clone()
        .zip(ctx.savings.clone())
        .zip(r)
        .zip(months.clone())
        .map(|(((b, s), r), n)| (b, s, r, n));
    let balance = inputs
        .clone()
        .and_then(|(b, s, r, n)| too_large(future_value(b, s, r, n)));

    let incomes = BOTH_ENDS
        .into_iter()
        .map(|w| income_at_rate(ctx, w, &balance, inflate))
        .collect();
    let gaps = targets
        .iter()
        .map(|t| gap_to_target(ctx, t, inflate, &inputs, &balance))
        .collect();
    let bridge = inputs
        .clone()
        .zip(balance.clone())
        .and_then(|((_, _, r, n), fv)| bridge_split(ctx.accounts, access, r, n, fv));

    ScenarioAtAge {
        scenario,
        annual_return_pct: annual_return.clone(),
        balance: balance.map(money),
        incomes,
        gaps,
        bridge,
    }
}

fn income_levels(
    ctx: &Context<'_>,
    balance: &Figure<Decimal>,
    rate: &Figure<Decimal>,
    inflate: &Figure<Decimal>,
) -> (IncomeLevels, Figure<Decimal>, Figure<Decimal>) {
    let gross = balance
        .clone()
        .zip(rate.clone())
        .and_then(|(b, w)| too_large(monthly_withdrawal(b, w)));
    let gross_real = gross
        .clone()
        .zip(inflate.clone())
        .and_then(|(g, f)| too_large(g.checked_div(f)));
    let net_real = gross_real
        .clone()
        .zip(ctx.tax.clone())
        .map(|(g, t)| g * (Decimal::ONE - ratio(t)));
    (
        IncomeLevels {
            gross_nominal: gross.map(money),
            gross_real: gross_real.clone().map(money),
            net_real: net_real.clone().map(money),
        },
        gross_real,
        net_real,
    )
}

fn income_at_rate(
    ctx: &Context<'_>,
    end: RangeEnd,
    balance: &Figure<Decimal>,
    inflate: &Figure<Decimal>,
) -> IncomeAtRate {
    let rate = pick(&ctx.rates, end);
    let (at_balance, gross_real, net_real) = income_levels(ctx, balance, &rate, inflate);
    let after_drops = MARKET_DROPS_PCT
        .iter()
        .map(|drop| {
            let keep = Decimal::ONE - ratio(Decimal::from(*drop));
            let dropped = balance.clone().map(|b| b * keep);
            income_levels(ctx, &dropped, &rate, inflate).0
        })
        .collect();
    let after_tax = ctx.tax.value().is_some();
    let withdrawal = if after_tax { net_real } else { gross_real };
    IncomeAtRate {
        rate: end,
        annual_rate_pct: rate,
        at_balance,
        after_drops,
        total_real: withdrawal
            .zip(ctx.other_income.clone())
            .map(|(w, o)| money(w + o)),
        after_tax,
    }
}

fn gap_to_target(
    ctx: &Context<'_>,
    target: &TargetBalance,
    inflate: &Figure<Decimal>,
    inputs: &Figure<(Decimal, Decimal, Decimal, u32)>,
    balance: &Figure<Decimal>,
) -> GapToTarget {
    // Unrounded, so the solve below is exact.
    let target_nominal = target_real(ctx, target.spending, target.rate)
        .zip(inflate.clone())
        .and_then(|(t, f)| too_large(t.checked_mul(f)));
    let gap = target_nominal
        .clone()
        .zip(balance.clone())
        .map(|(t, fv)| t - fv);
    let solved = target_nominal
        .zip(inputs.clone())
        .zip(gap.clone())
        .map(|((t, (b, s, r, n)), gap)| (t, b, s, r, n, gap));
    let needed =
        solved
            .clone()
            .and_then(|(t, b, s, r, n, gap)| match saving_to_reach(t, b, r, n) {
                Some(total) => Figure::Value(total.max(Decimal::ZERO)),
                None if n == 0 && gap <= Decimal::ZERO => Figure::Value(s.max(Decimal::ZERO)),
                None if n == 0 => Figure::Undefined(Undefined::NoMonthsLeft),
                None => Figure::Undefined(Undefined::TooLarge),
            });
    let extra = solved.and_then(|(_, _, _, r, n, gap)| {
        if gap <= Decimal::ZERO {
            return Figure::Value(Decimal::ZERO);
        }
        if n == 0 {
            return Figure::Undefined(Undefined::NoMonthsLeft);
        }
        too_large(annuity_factor(r, n).and_then(|a| gap.checked_div(a)))
    });
    GapToTarget {
        spending: target.spending,
        rate: target.rate,
        gap: gap.map(money),
        monthly_saving_needed: needed.map(money),
        extra_monthly_saving: extra.map(money),
    }
}

fn bridge_split(
    accounts: &[AccountBalance],
    access: &[AccountAccessAtAge],
    r: Decimal,
    n: u32,
    fv: Decimal,
) -> Figure<BridgeSplit> {
    let Some(g) = growth_factor(r, n) else {
        return Figure::Undefined(Undefined::TooLarge);
    };
    let mut split = BridgeSplit {
        per_account: Vec::with_capacity(accounts.len()),
        reachable: Money::ZERO,
        partly: Money::ZERO,
        locked: Money::ZERO,
        unknown: Money::ZERO,
        new_savings: Money::ZERO,
    };
    let mut grown_total = Decimal::ZERO;
    for (a, acc) in accounts.iter().zip(access) {
        let Some(grown) = a.value.as_decimal().checked_mul(g) else {
            return Figure::Undefined(Undefined::TooLarge);
        };
        grown_total += grown;
        let grown = money(grown);
        split.per_account.push(grown);
        let bucket = match acc.access {
            Access::Reachable(_) => &mut split.reachable,
            Access::Partly => &mut split.partly,
            Access::Locked(_) => &mut split.locked,
            Access::Unknown(_) => &mut split.unknown,
        };
        *bucket += grown;
    }
    split.new_savings = money(fv - grown_total);
    Figure::Value(split)
}

pub(super) fn years_to_target(
    ctx: &Context<'_>,
    annual_return: Figure<Decimal>,
    spending: RangeEnd,
    rate: RangeEnd,
) -> Figure<Option<TargetReached>> {
    ctx.balance
        .clone()
        .zip(ctx.savings.clone())
        .zip(annual_return.map(monthly_rate))
        .zip(target_real(ctx, spending, rate))
        .zip(ctx.inflation.clone())
        .zip(ctx.base_year.clone())
        .and_then(|(((((b, s), r), target), i), base)| {
            too_large(first_month_reaching(ctx.today, b, s, r, target, i, base))
        })
        .map(|search| {
            let found = match search {
                Search::Reached(m) => Some(m),
                Search::NotWithinHorizon => None,
            };
            found.map(|m| {
                let index = i64::from(ctx.today.month0()) + i64::from(m);
                let year = ctx.today.year() + i32::try_from(index / 12).unwrap_or(i32::MAX);
                let month = u32::try_from(index % 12).unwrap_or(0) + 1;
                TargetReached {
                    months: m,
                    year,
                    month,
                    age: ctx.birth_year.value().map(|b| year - b),
                }
            })
        })
}

/// The outcome of the month-by-month search.
enum Search {
    /// Reached in month `m` (0 = this month).
    Reached(u32),
    /// Not within [`YEARS_TO_TARGET_HORIZON`].
    NotWithinHorizon,
}

/// The first month whose balance reaches the base-year target inflated to
/// that month's year. `None` on overflow.
fn first_month_reaching(
    today: NaiveDate,
    balance: Decimal,
    saving: Decimal,
    r: Decimal,
    target_real: Decimal,
    inflation_pct: Decimal,
    base_year: i32,
) -> Option<Search> {
    let step = Decimal::ONE.checked_add(r)?;
    let yearly = Decimal::ONE.checked_add(ratio(inflation_pct))?;
    let mut factor = inflation_factor(inflation_pct, today.year() - base_year)?;
    let mut month0 = today.month0();
    let mut b = balance;
    for m in 0..=YEARS_TO_TARGET_HORIZON * 12 {
        if b >= target_real.checked_mul(factor)? {
            return Some(Search::Reached(m));
        }
        b = b.checked_mul(step)?.checked_add(saving)?;
        month0 += 1;
        if month0 == 12 {
            month0 = 0;
            factor = factor.checked_mul(yearly)?;
        }
    }
    Some(Search::NotWithinHorizon)
}
