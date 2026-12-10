//! Server-only formatting of a `RetirementProjectionReport` into the
//! projections DTOs ([`super::retirement_projections`]). Pure: no I/O.

use rust_decimal::Decimal;

use budget_app_services::RetirementProjectionReport;
use budget_domain::money::Money;
use budget_domain::retirement_projection::{
    Access, AgeProjection, AgeSlot, Figure, IncomeLevels, OtherIncomeStatus, RangeEnd,
    RetirementProjection, Scenario, TargetReached, YEARS_TO_TARGET_HORIZON,
};

use super::retirement_projections::{
    AccessDto, AgeDto, BridgeRowDto, CellDto, IncomeRowDto, ProjectionDto, TargetRowDto,
    YearsRowDto,
};

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Map the report to the wire shape.
#[must_use]
pub(crate) fn to_dto(report: &RetirementProjectionReport) -> ProjectionDto {
    let p = &report.projection;
    let scenario_labels: Vec<String> = p
        .scenarios
        .iter()
        .map(|(s, pct)| scenario_label(*s, pct))
        .collect();
    let years_rows = target_labels(p)
        .into_iter()
        .map(|(spending, rate, label)| YearsRowDto {
            label,
            cells: p
                .years_to_target
                .iter()
                .filter(|y| y.spending == spending && y.rate == rate)
                .map(|y| figure(&y.reached, |r| years_text(r.as_ref())))
                .collect(),
        })
        .collect();
    ProjectionDto {
        base_year: p
            .spending_base_year
            .map_or_else(|| "base-year".to_owned(), |y| y.to_string()),
        tax_entered: p.retirement_tax_rate_pct.is_some(),
        input_lines: input_lines(report),
        ages: p
            .ages
            .iter()
            .map(|slot| age_dto(p, slot, &scenario_labels))
            .collect(),
        scenario_labels,
        years_rows,
        missing: p.missing.iter().map(|m| m.label().to_owned()).collect(),
    }
}

// ---------------------------------------------------------------------------
// Cells
// ---------------------------------------------------------------------------

fn cell(text: String) -> CellDto {
    CellDto { text, note: None }
}

fn blank<T>(f: &Figure<T>) -> CellDto {
    let note = match f {
        Figure::Value(_) => None,
        Figure::NotEnoughData { missing } => Some(format!(
            "needs: {}",
            missing
                .iter()
                .map(|m| m.label())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        Figure::Undefined(u) => Some(u.label().to_owned()),
    };
    CellDto {
        text: "—".to_owned(),
        note,
    }
}

fn figure<T>(f: &Figure<T>, show: impl Fn(&T) -> String) -> CellDto {
    match f {
        Figure::Value(v) => cell(show(v)),
        other => blank(other),
    }
}

/// Nearest $1,000, for projected balances, targets, gaps and the bridge.
const ROUGH_BALANCE: Decimal = Decimal::from_parts(1000, 0, 0, false, 0);
/// Nearest $10, for projected monthly amounts.
const ROUGH_MONTHLY: Decimal = Decimal::from_parts(10, 0, 0, false, 0);

/// A projected amount, rounded to `step` and marked "≈": projections are best
/// estimates for the overall picture, so they never show cents (owner,
/// 2026-12-10). The owner's own inputs and today's balances stay exact.
fn rough_cell(f: &Figure<Money>, step: Decimal) -> CellDto {
    figure(f, |m| rough(*m, step))
}

/// "≈$346,000" / "≈−$12,000".
#[must_use]
pub(crate) fn rough(m: Money, step: Decimal) -> String {
    let rounded = (m.as_decimal() / step)
        .round_dp_with_strategy(0, rust_decimal::RoundingStrategy::MidpointAwayFromZero)
        * step;
    let whole = usd(Money::from_decimal(rounded));
    format!("≈{}", whole.strip_suffix(".00").unwrap_or(&whole))
}

/// "$1,234,567.89" / "−$12.00".
#[must_use]
pub(crate) fn usd(m: Money) -> String {
    let d = m.round_to_cents().as_decimal();
    let negative = d.is_sign_negative() && !d.is_zero();
    let s = format!("{:.2}", d.abs());
    let (whole, cents) = s.split_once('.').unwrap_or((&s, "00"));
    let mut grouped = String::new();
    for (i, ch) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    format!("{}${grouped}.{cents}", if negative { "−" } else { "" })
}

fn pct(d: Decimal) -> String {
    format!("{}%", d.normalize())
}

fn scenario_label(s: Scenario, pct_figure: &Figure<Decimal>) -> String {
    let name = match s {
        Scenario::Low => "Low",
        Scenario::Mid => "Mid",
        Scenario::High => "High",
    };
    match pct_figure.value() {
        Some(p) => format!("{name} ({})", pct(*p)),
        None => format!("{name} (—)"),
    }
}

fn end_name(e: RangeEnd) -> &'static str {
    match e {
        RangeEnd::Low => "low",
        RangeEnd::High => "high",
    }
}

/// `(spending end, rate end, "$8,000.00 a month at 6%")` for each target pair,
/// in the projection's order.
fn target_labels(p: &RetirementProjection) -> Vec<(RangeEnd, RangeEnd, String)> {
    let mut seen = Vec::new();
    for y in &p.years_to_target {
        if !seen
            .iter()
            .any(|(s, r, _)| *s == y.spending && *r == y.rate)
        {
            let spending = p
                .spending_target(y.spending)
                .map_or_else(|| format!("spending {}", end_name(y.spending)), usd);
            let rate = p
                .withdrawal_rate(y.rate)
                .map_or_else(|| format!("withdrawal {}", end_name(y.rate)), pct);
            seen.push((y.spending, y.rate, format!("{spending} a month at {rate}")));
        }
    }
    seen
}

fn years_text(r: Option<&TargetReached>) -> String {
    match r {
        None => format!("not within {YEARS_TO_TARGET_HORIZON} years"),
        Some(t) => {
            let when = format!(
                "{} {}",
                MONTHS
                    .get(usize::try_from(t.month.saturating_sub(1)).unwrap_or(0))
                    .copied()
                    .unwrap_or("?"),
                t.year
            );
            let age = t.age.map(|a| format!(", age {a}")).unwrap_or_default();
            if t.months == 0 {
                format!("already there ({when}{age})")
            } else {
                format!("{} yr {} mo ({when}{age})", t.months / 12, t.months % 12)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

fn input_lines(report: &RetirementProjectionReport) -> Vec<String> {
    let p = &report.projection;
    let mut lines = Vec::new();
    let as_of = p
        .balances_as_of
        .map(|d| format!(" as saved on {d}"))
        .unwrap_or_default();
    lines.push(match p.current_balance.value() {
        Some(b) => format!("Investment balance: {}{as_of}.", usd(*b)),
        None => "Investment balance: no saved account values yet.".to_owned(),
    });
    if !p.estimated_accounts.is_empty() {
        lines.push(format!(
            "Estimated or partial values: {}.",
            p.estimated_accounts.join(", ")
        ));
    }
    if !report.not_investment_accounts.is_empty() {
        lines.push(format!(
            "Left out (not investment accounts): {}.",
            report.not_investment_accounts.join(", ")
        ));
    }
    if !report.accounts_without_value.is_empty() {
        lines.push(format!(
            "Investment accounts with no saved value that day: {}.",
            report.accounts_without_value.join(", ")
        ));
    }
    lines.push(match p.monthly_savings.value() {
        Some(s) => format!(
            "Monthly savings: {} (ledger average income − spending over {} month{}), added at \
             the end of each month.",
            usd(s.amount),
            s.months_observed,
            if s.months_observed == 1 { "" } else { "s" }
        ),
        None => "Monthly savings: the ledger has no complete months yet.".to_owned(),
    });
    let others: Vec<String> = p
        .other_income
        .iter()
        .map(|o| {
            let name = o.source.label();
            match o.status {
                OtherIncomeStatus::Counted(m) => format!("{name} {} counted", usd(m)),
                OtherIncomeStatus::MissingAmount => format!("{name} marked to count, no amount"),
                OtherIncomeStatus::NotCounted => format!("{name} not counted"),
                OtherIncomeStatus::NotDecided => format!("{name} not decided (not counted)"),
            }
        })
        .collect();
    lines.push(format!(
        "Other income: {}. Counted amounts are added as entered (read as base-year dollars, \
         untaxed).",
        others.join("; ")
    ));
    lines
}

fn age_dto(p: &RetirementProjection, slot: &AgeSlot, scenario_labels: &[String]) -> AgeDto {
    let Some(a) = slot.projection.value() else {
        let label = match slot.end {
            RangeEnd::Low => "Retire at age (low)",
            RangeEnd::High => "Retire at age (high)",
        };
        return AgeDto {
            heading: label.to_owned(),
            not_entered: Some("not entered".to_owned()),
            income_rows: Vec::new(),
            target_rows: Vec::new(),
            scenario_labels: scenario_labels.to_vec(),
            bridge_rows: Vec::new(),
            access: Vec::new(),
        };
    };
    AgeDto {
        heading: age_heading(a),
        not_entered: None,
        income_rows: income_rows(a, scenario_labels),
        target_rows: target_rows(p, a),
        scenario_labels: scenario_labels.to_vec(),
        bridge_rows: bridge_rows(a, scenario_labels),
        access: a
            .access
            .iter()
            .map(|x| AccessDto {
                label: x.label.clone(),
                access: access_text(x.access),
            })
            .collect(),
    }
}

fn age_heading(a: &AgeProjection) -> String {
    match (a.retirement_year.value(), a.months_until.value()) {
        (Some(y), Some(0)) => format!(
            "Retire at {}: counted to January {y}, which has already come",
            a.age
        ),
        (Some(y), Some(n)) => format!(
            "Retire at {}: counted to January {y} (the year you turn {}), {n} months away",
            a.age, a.age
        ),
        _ => format!("Retire at {} (needs: Birth year)", a.age),
    }
}

/// Drop-case income: after tax in base-year dollars when a tax rate is
/// entered, else before tax.
fn level_cell(l: &IncomeLevels, tax: bool) -> CellDto {
    rough_cell(if tax { &l.net_real } else { &l.gross_real }, ROUGH_MONTHLY)
}

fn income_rows(a: &AgeProjection, scenario_labels: &[String]) -> Vec<IncomeRowDto> {
    let mut rows = Vec::new();
    for (s, label) in a.scenarios.iter().zip(scenario_labels) {
        for inc in &s.incomes {
            let drop = |i: usize| {
                inc.after_drops
                    .get(i)
                    .map_or_else(CellDto::default, |l| level_cell(l, inc.after_tax))
            };
            rows.push(IncomeRowDto {
                scenario: label.clone(),
                rate: figure(&inc.annual_rate_pct, |d| pct(*d)),
                balance: rough_cell(&s.balance, ROUGH_BALANCE),
                nominal: rough_cell(&inc.at_balance.gross_nominal, ROUGH_MONTHLY),
                real: rough_cell(&inc.at_balance.gross_real, ROUGH_MONTHLY),
                after_tax: rough_cell(&inc.at_balance.net_real, ROUGH_MONTHLY),
                total: rough_cell(&inc.total_real, ROUGH_MONTHLY),
                drop_20: drop(0),
                drop_30: drop(1),
            });
        }
    }
    rows
}

fn target_rows(p: &RetirementProjection, a: &AgeProjection) -> Vec<TargetRowDto> {
    let labels = target_labels(p);
    a.targets
        .iter()
        .map(|t| {
            let label = labels
                .iter()
                .find(|(s, r, _)| *s == t.spending && *r == t.rate)
                .map(|(_, _, l)| l.clone())
                .unwrap_or_default();
            let per =
                |pick: &dyn Fn(&budget_domain::retirement_projection::GapToTarget) -> CellDto| {
                    a.scenarios
                        .iter()
                        .map(|s| {
                            s.gaps
                                .iter()
                                .find(|g| g.spending == t.spending && g.rate == t.rate)
                                .map_or_else(CellDto::default, pick)
                        })
                        .collect()
                };
            TargetRowDto {
                label,
                real: rough_cell(&t.real, ROUGH_BALANCE),
                nominal: rough_cell(&t.nominal, ROUGH_BALANCE),
                gaps: per(&|g| rough_cell(&g.gap, ROUGH_BALANCE)),
                extra: per(&|g| rough_cell(&g.extra_monthly_saving, ROUGH_MONTHLY)),
                needed: per(&|g| rough_cell(&g.monthly_saving_needed, ROUGH_MONTHLY)),
            }
        })
        .collect()
}

fn bridge_rows(a: &AgeProjection, scenario_labels: &[String]) -> Vec<BridgeRowDto> {
    a.scenarios
        .iter()
        .zip(scenario_labels)
        .map(|(s, label)| {
            let part = |f: fn(&budget_domain::retirement_projection::BridgeSplit) -> Money| match &s
                .bridge
            {
                Figure::Value(b) => cell(rough(f(b), ROUGH_BALANCE)),
                other => blank(other),
            };
            BridgeRowDto {
                scenario: label.clone(),
                reachable: part(|b| b.reachable),
                partly: part(|b| b.partly),
                locked: part(|b| b.locked),
                unknown: part(|b| b.unknown),
                new_savings: part(|b| b.new_savings),
            }
        })
        .collect()
}

fn access_text(a: Access) -> String {
    a.describe()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn usd_groups_thousands_and_keeps_cents() {
        assert_eq!(usd(Money::from_minor(34_581_902)), "$345,819.02");
        assert_eq!(usd(Money::from_minor(100)), "$1.00");
        assert_eq!(usd(Money::from_minor(-123_456)), "−$1,234.56");
        assert_eq!(usd(Money::ZERO), "$0.00");
        assert_eq!(usd(Money::from_minor(99_999_999)), "$999,999.99");
    }

    #[test]
    fn projections_are_rounded_and_marked_rough() {
        assert_eq!(
            rough(Money::from_minor(34_581_902), ROUGH_BALANCE),
            "≈$346,000"
        );
        assert_eq!(rough(Money::from_minor(266_680), ROUGH_MONTHLY), "≈$2,670");
        assert_eq!(
            rough(Money::from_minor(-1_250_000), ROUGH_BALANCE),
            "≈−$13,000"
        );
        assert_eq!(rough(Money::ZERO, ROUGH_BALANCE), "≈$0");
    }

    #[test]
    fn a_blank_cell_says_what_it_needs() {
        use budget_domain::retirement_projection::ProjectionInput as I;
        let f: Figure<Money> = Figure::NotEnoughData {
            missing: vec![I::BirthYear, I::Inflation],
        };
        let c = rough_cell(&f, ROUGH_BALANCE);
        assert_eq!(c.text, "—");
        assert_eq!(c.note.as_deref(), Some("needs: Birth year, Inflation"));
    }
}
