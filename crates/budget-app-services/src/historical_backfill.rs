//! Historical spreadsheet backfill parser & annual actuals / inflation planner
//! (`BUDGET-CUTOVER-1` historical backfill carve-out, `ORCH-CONTEXT-OVERRIDE-1`,
//! `BUDGET-MONEY-1`).
//!
//! Pure domain/service logic with zero I/O so it can be reused by both the
//! idempotent `backfill-historical` CLI importer and the in-app Annual Actuals
//! & March-reset budget planning view.

use std::collections::BTreeMap;
use std::str::FromStr;

use budget_domain::money::Money;
use chrono::NaiveDate;
use rust_decimal::Decimal;

/// One dated entry parsed from a monthly spreadsheet tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoricalEntry {
    /// Calendar date resolved from the tab's `(year, month)` and `MM/DD` cell.
    pub date: NaiveDate,
    /// Raw category header name from row 1 (trimmed).
    pub category_name: String,
    /// Signed exact amount (negative = expense, positive = refund/credit).
    pub amount: Money,
}

/// Complete parsed representation of one monthly spreadsheet tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHistoricalMonth {
    /// Calendar year (e.g. `2026`).
    pub year: i32,
    /// Calendar month `1..=12`.
    pub month: u32,
    /// Budgeted monthly net pay from the `Budget` row's `Total` cell, if present.
    pub budgeted_income: Option<Money>,
    /// All non-zero dated category entries in chronological row order.
    pub entries: Vec<HistoricalEntry>,
}

/// Parse an accounting-formatted currency cell into exact [`Money`]
/// (`BUDGET-MONEY-1`).
///
/// Supports:
/// - Accounting negatives: `"$ (2,400.00)"`, `"($18.99)"`, `"(141.71)"`
/// - Signed negatives: `"-141.71"`, `"-$49.06"`
/// - Positives: `"$ 67.40"`, `"5836.03"`, `"$1,100.00"`
/// - Zero / blank dashes: `""`, `"$ -"`, `"-"`, `"$ -   "` -> `Ok(None)`
///
/// # Errors
/// Returns an error message when a non-empty cell cannot be parsed as a valid
/// decimal amount.
pub fn parse_sheet_money(raw: &str) -> Result<Option<Money>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    // Detect accounting parentheses before stripping symbols.
    let mut negative = false;
    let mut s = trimmed.replace('$', "");
    s = s.trim().to_owned();
    if s.is_empty() || s == "-" || s == "—" || s == "–" {
        return Ok(None);
    }
    if s.starts_with('(') && s.ends_with(')') {
        negative = true;
        s = s[1..s.len() - 1].trim().to_owned();
    }
    if let Some(rest) = s.strip_prefix('-') {
        negative = !negative;
        s = rest.trim().to_owned();
    }
    s = s.replace([',', ' '], "");
    if s.is_empty() || s == "-" {
        return Ok(None);
    }

    let dec = Decimal::from_str(&s)
        .map_err(|_| format!("invalid currency cell '{trimmed}'"))?
        .round_dp(2);
    if dec.is_zero() {
        return Ok(None);
    }
    let signed = if negative { -dec } else { dec };
    Ok(Some(Money::from_decimal(signed)))
}

/// Parse a monthly spreadsheet tab exported as TSV (tab-separated values) into
/// [`ParsedHistoricalMonth`].
///
/// Expected layout (matching Zach's monthly Google Sheet tabs):
/// - Row 1: `Date`, category headers..., `Total` (and optional `Notes:`)
/// - Optional Row 2: `Budget`, per-category budgets..., budgeted income in `Total`
/// - Dated rows: `MM/DD` (or `YYYY-MM-DD`) in column 0
/// - Stops before `Total per month` / `Remainder` summary rows.
///
/// # Errors
/// Returns an error if the header row is missing or a numeric cell is malformed.
pub fn parse_monthly_sheet_tsv(
    year: i32,
    month: u32,
    tsv: &str,
) -> Result<ParsedHistoricalMonth, String> {
    let mut lines = tsv.lines();
    let header_line = lines
        .next()
        .ok_or_else(|| "empty spreadsheet tab".to_owned())?;
    let headers: Vec<String> = header_line
        .split('\t')
        .map(|h| h.trim().to_owned())
        .collect();
    if headers.len() < 2 {
        return Err("spreadsheet tab header must have at least Date and one category".to_owned());
    }

    let total_col = headers.iter().position(|h| h.eq_ignore_ascii_case("Total"));
    let stop_col = total_col.unwrap_or(headers.len());

    let mut budgeted_income: Option<Money> = None;
    let mut entries = Vec::new();

    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        let label = cols.first().copied().unwrap_or("").trim();
        if label.is_empty() {
            continue;
        }

        let lower = label.to_ascii_lowercase();
        if lower.starts_with("total") || lower.starts_with("remainder") {
            break;
        }
        if lower == "budget" {
            if let Some(t_idx) = total_col
                && let Some(raw_total) = cols.get(t_idx)
            {
                budgeted_income = parse_sheet_money(raw_total)?;
            }
            continue;
        }

        let Some(date) = parse_sheet_row_date(year, month, label) else {
            continue;
        };

        for (col_idx, raw_cell) in cols.iter().enumerate().take(stop_col).skip(1) {
            let Some(cat_name) = headers.get(col_idx) else {
                continue;
            };
            if cat_name.is_empty() {
                continue;
            }
            if let Some(amount) = parse_sheet_money(raw_cell)? {
                entries.push(HistoricalEntry {
                    date,
                    category_name: cat_name.clone(),
                    amount,
                });
            }
        }
    }

    Ok(ParsedHistoricalMonth {
        year,
        month,
        budgeted_income,
        entries,
    })
}

fn parse_sheet_row_date(year: i32, month: u32, raw: &str) -> Option<NaiveDate> {
    if let Ok(iso) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return Some(iso);
    }
    let parts: Vec<&str> = raw.split('/').collect();
    if parts.len() == 2 {
        let m: u32 = parts[0].trim().parse().ok()?;
        let d: u32 = parts[1].trim().parse().ok()?;
        if m == month {
            return NaiveDate::from_ymd_opt(year, m, d);
        }
        return NaiveDate::from_ymd_opt(year, m, d);
    }
    None
}

/// Normalize a historical spreadsheet category header for case/typo-tolerant
/// matching against active budget category names.
#[must_use]
pub fn normalize_historical_category_name(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "international travel accomidations" => "international travel accommodations".to_owned(),
        "internation travel trasportation" | "international travel trasportation" => {
            "international travel transportation".to_owned()
        }
        _ => lower,
    }
}

/// One category's annual actuals and inflation-adjusted monthly budget target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnualCategoryActual {
    /// Category display name.
    pub category_name: String,
    /// Number of months in the year with recorded spend in this category.
    pub active_months: u32,
    /// Total settled outflow for the year (positive magnitude for clear display).
    pub ytd_actual: Money,
    /// Average monthly actual across `months_observed` (`ytd_actual / months_observed`).
    pub monthly_average: Money,
    /// Inflation-adjusted monthly target (`monthly_average × (1 + inflation_pct / 100)`).
    pub inflation_adjusted_monthly: Money,
}

/// Annual summary used for year-end review and March raise / new-year budget planning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnualActualsReport {
    /// Calendar year analyzed.
    pub year: i32,
    /// Number of months with recorded activity included in the average denominator.
    pub months_observed: u32,
    /// Inflation percentage applied (e.g. `3.00` for +3.0%).
    pub inflation_pct: Decimal,
    /// Per-category rows sorted by descending YTD actual spend.
    pub categories: Vec<AnnualCategoryActual>,
    /// Total settled actual expenses across the year (positive magnitude).
    pub total_ytd_actual: Money,
    /// Total average monthly actual spend.
    pub total_monthly_average: Money,
    /// Total inflation-adjusted monthly budget target.
    pub total_inflation_adjusted_monthly: Money,
}

/// Compute an exact-Decimal [`AnnualActualsReport`] from `(month, category_name, signed_amount)`
/// settled expense records (`BUDGET-MONEY-1`).
///
/// Negative `signed_amount` represents an outflow (expense); positive values
/// reduce the category's net outflow (e.g. refunds).
#[must_use]
pub fn compute_annual_actuals_report(
    year: i32,
    records: &[(u32, String, Money)],
    inflation_pct: Decimal,
) -> AnnualActualsReport {
    let mut months_seen: std::collections::BTreeSet<u32> = std::collections::BTreeSet::new();
    let mut by_cat: BTreeMap<String, (std::collections::BTreeSet<u32>, Decimal)> = BTreeMap::new();

    for (month, cat_name, signed_amount) in records {
        months_seen.insert(*month);
        let entry = by_cat
            .entry(cat_name.clone())
            .or_insert_with(|| (std::collections::BTreeSet::new(), Decimal::ZERO));
        entry.0.insert(*month);
        // Flip sign so outflows are positive magnitudes in the annual planning table.
        entry.1 += -signed_amount.as_decimal();
    }

    let months_observed = u32::try_from(months_seen.len()).unwrap_or(0);
    let divisor = Decimal::from(months_observed.max(1));
    let factor = Decimal::ONE + (inflation_pct / Decimal::from(100));

    let mut categories: Vec<AnnualCategoryActual> = by_cat
        .into_iter()
        .map(|(category_name, (cat_months, ytd_dec))| {
            let ytd = ytd_dec.round_dp(2);
            let monthly_avg = (ytd / divisor).round_dp(2);
            let inflated = (monthly_avg * factor).round_dp(2);
            AnnualCategoryActual {
                category_name,
                active_months: u32::try_from(cat_months.len()).unwrap_or(0),
                ytd_actual: Money::from_decimal(ytd),
                monthly_average: Money::from_decimal(monthly_avg),
                inflation_adjusted_monthly: Money::from_decimal(inflated),
            }
        })
        .collect();

    categories.sort_by(|a, b| {
        b.ytd_actual
            .as_decimal()
            .cmp(&a.ytd_actual.as_decimal())
            .then_with(|| a.category_name.cmp(&b.category_name))
    });

    let total_ytd: Decimal = categories.iter().map(|c| c.ytd_actual.as_decimal()).sum();
    let total_avg = (total_ytd / divisor).round_dp(2);
    let total_inflated = (total_avg * factor).round_dp(2);

    AnnualActualsReport {
        year,
        months_observed,
        inflation_pct,
        categories,
        total_ytd_actual: Money::from_decimal(total_ytd.round_dp(2)),
        total_monthly_average: Money::from_decimal(total_avg),
        total_inflation_adjusted_monthly: Money::from_decimal(total_inflated),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::*;

    #[test]
    fn parse_sheet_money_handles_accounting_parens_bare_negatives_and_dashes() {
        assert_eq!(
            parse_sheet_money(" $ (2,400.00) ").expect("ok"),
            Some(Money::from_minor(-240_000))
        );
        assert_eq!(
            parse_sheet_money("-141.71").expect("ok"),
            Some(Money::from_minor(-14_171))
        );
        assert_eq!(
            parse_sheet_money(" $ 67.40 ").expect("ok"),
            Some(Money::from_minor(6_740))
        );
        assert_eq!(
            parse_sheet_money("5836.03").expect("ok"),
            Some(Money::from_minor(583_603))
        );
        assert_eq!(parse_sheet_money(" $ -   ").expect("ok"), None);
        assert_eq!(parse_sheet_money("").expect("ok"), None);
    }

    #[test]
    fn parse_monthly_sheet_tsv_extracts_budget_and_dated_entries_and_stops_at_totals() {
        let sample = "\
Date\tRent\tGroceries\tOther\tTotal\tNotes:
Budget\t $ 2,400.00 \t $ 500.00 \t $ (49.06)\t5836.03\t
11/01\t $ (2,400.00)\t\t $ (809.80)\t $ (3,209.80)\t
11/03\t\t $ (16.24)\t-141.71\t $ (157.95)\t
Total per month\t $ (2,400.00)\t $ (16.24)\t $ (951.51)\t $ (3,367.75)\t
Remainder\t $ -   \t $ 483.76 \t $ (1,000.57)\t $ (1,762.92)\t";

        let parsed = parse_monthly_sheet_tsv(2026, 11, sample).expect("valid tsv");
        assert_eq!(parsed.budgeted_income, Some(Money::from_minor(583_603)));
        assert_eq!(parsed.entries.len(), 4);
        assert_eq!(
            parsed.entries[0],
            HistoricalEntry {
                date: NaiveDate::from_ymd_opt(2026, 11, 1).unwrap_or_default(),
                category_name: "Rent".to_owned(),
                amount: Money::from_minor(-240_000),
            }
        );
        assert_eq!(parsed.entries[3].category_name, "Other");
        assert_eq!(parsed.entries[3].amount, Money::from_minor(-14_171));
    }

    #[test]
    fn compute_annual_actuals_report_calculates_averages_and_inflation_targets() {
        let records = vec![
            (1, "Rent".to_owned(), Money::from_minor(-240_000)),
            (2, "Rent".to_owned(), Money::from_minor(-240_000)),
            (1, "Groceries".to_owned(), Money::from_minor(-40_000)),
            (2, "Groceries".to_owned(), Money::from_minor(-60_000)),
        ];
        let report = compute_annual_actuals_report(2026, &records, Decimal::new(300, 2)); // 3.00%
        assert_eq!(report.months_observed, 2);
        assert_eq!(report.categories.len(), 2);
        assert_eq!(report.categories[0].category_name, "Rent");
        assert_eq!(report.categories[0].ytd_actual, Money::from_minor(480_000));
        assert_eq!(
            report.categories[0].monthly_average,
            Money::from_minor(240_000)
        );
        assert_eq!(
            report.categories[0].inflation_adjusted_monthly,
            Money::from_minor(247_200)
        );
        assert_eq!(report.categories[1].category_name, "Groceries");
        assert_eq!(
            report.categories[1].monthly_average,
            Money::from_minor(50_000)
        );
        assert_eq!(
            report.categories[1].inflation_adjusted_monthly,
            Money::from_minor(51_500)
        );
        assert_eq!(report.total_monthly_average, Money::from_minor(290_000));
        assert_eq!(
            report.total_inflation_adjusted_monthly,
            Money::from_minor(298_700)
        );
    }
}
