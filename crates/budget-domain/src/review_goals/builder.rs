//! Picking and rounding the review figures ([`super::review_goals`]).

use rust_decimal::{Decimal, RoundingStrategy};

use super::{FigureUnit, NotComputed, ReviewFigure, ReviewGoalsInputs};
use crate::money::Money;
use crate::retirement_projection::{
    AgeProjection, Figure, MARKET_DROPS_PCT, RangeEnd, RetirementProjection, Scenario,
    ScenarioAtAge,
};

/// Round to the nearest `step` (halves away from zero).
pub(super) fn round_to(value: Decimal, step: Decimal) -> Decimal {
    if step.is_zero() {
        return value;
    }
    (value / step).round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero) * step
}

const THOUSAND: Decimal = Decimal::from_parts(1000, 0, 0, false, 0);
const TEN: Decimal = Decimal::from_parts(10, 0, 0, false, 0);
const TENTH: Decimal = Decimal::from_parts(1, 0, 0, false, 1);
const HUNDRED: Decimal = Decimal::from_parts(100, 0, 0, false, 0);

pub(super) const fn end_word(end: RangeEnd) -> &'static str {
    match end {
        RangeEnd::Low => "low",
        RangeEnd::High => "high",
    }
}

const fn scenario_word(s: Scenario) -> &'static str {
    match s {
        Scenario::Low => "low",
        Scenario::Mid => "mid",
        Scenario::High => "high",
    }
}

#[derive(Default)]
pub(super) struct Builder {
    pub(super) figures: Vec<ReviewFigure>,
    pub(super) not_computed: Vec<NotComputed>,
}

impl Builder {
    fn push(&mut self, id: String, label: String, value: Decimal, unit: FigureUnit) {
        let step = match unit {
            FigureUnit::Dollars => THOUSAND,
            FigureUnit::DollarsPerMonth => TEN,
            FigureUnit::Months | FigureUnit::Percent => TENTH,
            FigureUnit::Year => Decimal::ONE,
        };
        self.figures.push(ReviewFigure {
            id,
            label,
            value: round_to(value, step).normalize(),
            unit,
        });
    }

    fn money(&mut self, id: String, label: String, value: Money, unit: FigureUnit) {
        self.push(id, label, value.as_decimal(), unit);
    }

    pub(super) fn gap<T>(&mut self, label: &str, figure: &Figure<T>) {
        let reason = match figure {
            Figure::Value(_) => return,
            Figure::NotEnoughData { missing } => format!(
                "needs: {}",
                missing
                    .iter()
                    .map(|m| m.label())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Figure::Undefined(why) => why.label().to_owned(),
        };
        self.not_computed.push(NotComputed {
            label: label.to_owned(),
            reason,
        });
    }

    /// The owner's own inputs, so the review can name them.
    pub(super) fn inputs(&mut self, p: &RetirementProjection) {
        for end in [RangeEnd::Low, RangeEnd::High] {
            let w = end_word(end);
            if let Some(s) = p.spending_target(end) {
                self.money(
                    format!("spending_{w}"),
                    format!("Target monthly spending, {w} end (base-year $)"),
                    s,
                    FigureUnit::DollarsPerMonth,
                );
            }
            if let Some(r) = p.withdrawal_rate(end) {
                self.push(
                    format!("withdrawal_{w}"),
                    format!("Withdrawal, {w} end: % of the balance at the time, per year"),
                    r,
                    FigureUnit::Percent,
                );
            }
        }
        if let Some(t) = p.retirement_tax_rate_pct {
            self.push(
                "tax_rate".to_owned(),
                "Tax rate in retirement (as entered)".to_owned(),
                t,
                FigureUnit::Percent,
            );
        }
        for (s, r) in &p.scenarios {
            let w = scenario_word(*s);
            match r {
                Figure::Value(r) => self.push(
                    format!("return_{w}"),
                    format!("Annual return, {w} scenario"),
                    *r,
                    FigureUnit::Percent,
                ),
                other => self.gap(&format!("Annual return, {w} scenario"), other),
            }
        }
    }

    /// Where things stand today: balance, cash flow, buffer coverage.
    pub(super) fn today(&mut self, p: &RetirementProjection, inputs: ReviewGoalsInputs<'_>) {
        match &p.current_balance {
            Figure::Value(b) => self.money(
                "balance_now".to_owned(),
                "Investment balance today (latest saved values)".to_owned(),
                *b,
                FigureUnit::Dollars,
            ),
            other => self.gap("Investment balance today", other),
        }
        let Some(cf) = inputs.cash_flow.filter(|cf| cf.months_observed > 0) else {
            self.not_computed.push(NotComputed {
                label: "Monthly income, spending and savings".to_owned(),
                reason: "the ledger has no complete months yet".to_owned(),
            });
            return;
        };
        self.push(
            "cash_flow_months".to_owned(),
            "Months of ledger history the averages use".to_owned(),
            Decimal::from(cf.months_observed),
            FigureUnit::Months,
        );
        if let Some(i) = cf.avg_monthly_income {
            self.money(
                "income_month".to_owned(),
                "Average monthly income (posted only)".to_owned(),
                i,
                FigureUnit::DollarsPerMonth,
            );
        }
        if let Some(s) = cf.avg_monthly_spending {
            self.money(
                "spending_month".to_owned(),
                "Average monthly spending (from the ledger)".to_owned(),
                s,
                FigureUnit::DollarsPerMonth,
            );
            if s.is_positive() {
                self.push(
                    "buffer_months".to_owned(),
                    "Months of average spending the reserved cash buffer covers".to_owned(),
                    inputs.buffer_total.as_decimal() / s.as_decimal(),
                    FigureUnit::Months,
                );
            }
        }
        if let (Some(i), Some(s)) = (cf.avg_monthly_income, cf.avg_monthly_spending) {
            self.money(
                "savings_month".to_owned(),
                "Average monthly savings (income minus spending)".to_owned(),
                i - s,
                FigureUnit::DollarsPerMonth,
            );
        }
        if let Some(r) = cf.savings_rate {
            self.push(
                "savings_rate".to_owned(),
                "Savings rate (share of income kept)".to_owned(),
                r * HUNDRED,
                FigureUnit::Percent,
            );
        }
    }

    /// One retirement age: the year, balances, income, gaps and the bridge.
    pub(super) fn age(&mut self, a: &AgeProjection) {
        let age = a.age;
        match &a.retirement_year {
            Figure::Value(y) => self.push(
                format!("retire_{age}_year"),
                format!("Year retirement at {age} is counted from (January)"),
                Decimal::from(*y),
                FigureUnit::Year,
            ),
            other => self.gap(&format!("Retirement year at {age}"), other),
        }
        for s in &a.scenarios {
            let w = scenario_word(s.scenario);
            match &s.balance {
                Figure::Value(b) => self.money(
                    format!("balance_{age}_{w}"),
                    format!("Investment balance at {age}, {w} return (that year's $)"),
                    *b,
                    FigureUnit::Dollars,
                ),
                other => self.gap(&format!("Balance at {age}, {w} return"), other),
            }
        }
        if let Some(mid) = a.scenarios.iter().find(|s| s.scenario == Scenario::Mid) {
            self.mid_income(age, mid);
            self.mid_gaps(age, mid);
            self.mid_bridge(age, mid);
        }
    }

    fn mid_income(&mut self, age: i32, mid: &ScenarioAtAge) {
        for inc in &mid.incomes {
            let w = end_word(inc.rate);
            let tax = if inc.after_tax {
                "after tax"
            } else {
                "before tax"
            };
            match &inc.total_real {
                Figure::Value(v) => self.money(
                    format!("income_{age}_mid_w{w}"),
                    format!(
                        "Monthly income at {age}, mid return, {w} withdrawal, {tax}, \
                         with counted other income (base-year $)"
                    ),
                    *v,
                    FigureUnit::DollarsPerMonth,
                ),
                other => self.gap(&format!("Monthly income at {age}, {w} withdrawal"), other),
            }
            let worst = MARKET_DROPS_PCT.iter().zip(&inc.after_drops).next_back();
            if let Some((drop, levels)) = worst {
                match &levels.net_real {
                    Figure::Value(v) => self.money(
                        format!("income_{age}_mid_w{w}_drop{drop}"),
                        format!(
                            "Monthly income at {age}, mid return, {w} withdrawal, after a \
                             {drop}% market drop, {tax}, before other income (base-year $)"
                        ),
                        *v,
                        FigureUnit::DollarsPerMonth,
                    ),
                    other => self.gap(&format!("Income at {age} after a {drop}% drop"), other),
                }
            }
        }
    }

    fn mid_gaps(&mut self, age: i32, mid: &ScenarioAtAge) {
        let gaps: Vec<Money> = mid
            .gaps
            .iter()
            .filter_map(|g| g.gap.value().copied())
            .collect();
        let extra: Vec<Money> = mid
            .gaps
            .iter()
            .filter_map(|g| g.extra_monthly_saving.value().copied())
            .collect();
        if let Some(first) = mid.gaps.first()
            && gaps.is_empty()
        {
            self.gap(&format!("Gap to target at {age}"), &first.gap);
        }
        if let (Some(lo), Some(hi)) = (gaps.iter().min(), gaps.iter().max()) {
            self.money(
                format!("gap_{age}_mid_min"),
                format!(
                    "Smallest gap to the target at {age}, mid return (that year's $; \
                     negative = ahead)"
                ),
                *lo,
                FigureUnit::Dollars,
            );
            self.money(
                format!("gap_{age}_mid_max"),
                format!("Largest gap to the target at {age}, mid return (that year's $)"),
                *hi,
                FigureUnit::Dollars,
            );
        }
        if let (Some(lo), Some(hi)) = (extra.iter().min(), extra.iter().max()) {
            self.money(
                format!("extra_saving_{age}_mid_min"),
                format!(
                    "Least extra monthly saving needed to reach the target by {age}, \
                     mid return (negative = already enough)"
                ),
                *lo,
                FigureUnit::DollarsPerMonth,
            );
            self.money(
                format!("extra_saving_{age}_mid_max"),
                format!(
                    "Most extra monthly saving needed to reach the target by {age}, mid return"
                ),
                *hi,
                FigureUnit::DollarsPerMonth,
            );
        }
    }

    fn mid_bridge(&mut self, age: i32, mid: &ScenarioAtAge) {
        match &mid.bridge {
            Figure::Value(b) => {
                for (part, value, what) in [
                    ("reachable", b.reachable, "reachable at that age"),
                    ("partly", b.partly, "in Roth accounts (contributions only)"),
                    ("locked", b.locked, "locked until a later access age"),
                    (
                        "unknown",
                        b.unknown,
                        "of unknown access (profile not filled in)",
                    ),
                    (
                        "new_savings",
                        b.new_savings,
                        "from new savings, account not known",
                    ),
                ] {
                    self.money(
                        format!("bridge_{age}_mid_{part}"),
                        format!("Of the balance at {age} (mid return), the part {what}"),
                        value,
                        FigureUnit::Dollars,
                    );
                }
            }
            other => self.gap(&format!("Accounts reachable at {age}"), other),
        }
    }

    /// The target balance range (base-year $), from the first age computed.
    pub(super) fn targets(&mut self, p: &RetirementProjection) {
        let Some(age) = p.ages.iter().find_map(|s| s.projection.value()) else {
            return;
        };
        let reals: Vec<Money> = age
            .targets
            .iter()
            .filter_map(|t| t.real.value().copied())
            .collect();
        match (reals.iter().min(), reals.iter().max()) {
            (Some(lo), Some(hi)) => {
                self.money(
                    "target_min".to_owned(),
                    "Smallest target balance across the spending and withdrawal ranges \
                     (base-year $)"
                        .to_owned(),
                    *lo,
                    FigureUnit::Dollars,
                );
                self.money(
                    "target_max".to_owned(),
                    "Largest target balance across the spending and withdrawal ranges \
                     (base-year $)"
                        .to_owned(),
                    *hi,
                    FigureUnit::Dollars,
                );
            }
            _ => {
                if let Some(t) = age.targets.first() {
                    self.gap("Target balance", &t.real);
                }
            }
        }
    }

    /// When the mid scenario first reaches the target: soonest and latest.
    pub(super) fn years_to_target(&mut self, p: &RetirementProjection) {
        let mid: Vec<_> = p
            .years_to_target
            .iter()
            .filter(|y| y.scenario == Scenario::Mid)
            .collect();
        let reached: Vec<_> = mid
            .iter()
            .filter_map(|y| y.reached.value().copied().flatten())
            .collect();
        let soonest = reached.iter().min_by_key(|r| r.months);
        let latest = reached.iter().max_by_key(|r| r.months);
        for (id, which, r) in [
            ("soonest", "Soonest", soonest),
            ("latest", "Latest", latest),
        ] {
            if let Some(r) = r {
                let at = r
                    .age
                    .map_or_else(String::new, |a| format!(", at about age {a}"));
                self.push(
                    format!("reach_target_mid_{id}"),
                    format!(
                        "{which} year the balance reaches the target at the mid return, \
                         saving as today{at}"
                    ),
                    Decimal::from(r.year),
                    FigureUnit::Year,
                );
            }
        }
        if reached.is_empty() {
            match mid.first().map(|y| &y.reached) {
                Some(Figure::Value(None)) => self.not_computed.push(NotComputed {
                    label: "Year the target is reached (mid return)".to_owned(),
                    reason: "not within 60 years at today's savings".to_owned(),
                }),
                Some(other) => self.gap("Year the target is reached (mid return)", other),
                None => {}
            }
        }
    }
}
