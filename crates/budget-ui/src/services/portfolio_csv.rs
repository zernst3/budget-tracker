//! Smart brokerage CSV parser (WASM-clean, pure, exact `Decimal` math per
//! `BUDGET-MONEY-1`).
//!
//! Supports BOTH:
//! 1. Simple paste lines: `TICKER, SHARES[, COST_BASIS]`
//! 2. Raw multi-column brokerage CSV exports (Fidelity, Vanguard, Schwab,
//!    Robinhood, E*TRADE) with header detection, `$`/comma/quote stripping,
//!    cash/money-market/footer row filtering, multi-account splitting (via
//!    `Account Name` / `Account` column), and exact `Decimal` lot aggregation.

use std::collections::BTreeMap;
use std::str::FromStr;

use rust_decimal::Decimal;

use crate::services::portfolio_review::UploadedPositionDto;

/// One account's parsed holdings ready for per-account upsert.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedAccountHoldings {
    /// Sanitized account label (raw account numbers mechanically stripped).
    pub account_label: String,
    /// Account type string (`"investment"`, etc.).
    pub account_type: String,
    /// Aggregated equity holdings for this account.
    pub positions: Vec<UploadedPositionDto>,
    /// Number of non-equity/cash/footer/blank rows skipped during parsing.
    pub skipped_rows: usize,
}

/// RFC-4180 single-line CSV field splitter (handles leading spaces before quotes).
#[must_use]
fn split_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '"' if in_quotes => {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            }
            '"' if current.trim().is_empty() => {
                current.clear();
                in_quotes = true;
            }
            ',' if !in_quotes => {
                fields.push(current.trim().to_owned());
                current.clear();
            }
            other => current.push(other),
        }
    }
    fields.push(current.trim().to_owned());
    fields
}

#[derive(Debug, Default)]
struct BrokerageColumns {
    account: Option<usize>,
    symbol: Option<usize>,
    quantity: Option<usize>,
    cost_basis: Option<usize>,
}

impl BrokerageColumns {
    fn from_header(cols: &[String]) -> Option<Self> {
        let mut map = Self::default();
        for (idx, raw) in cols.iter().enumerate() {
            let h = raw
                .trim()
                .trim_start_matches('\u{feff}')
                .to_ascii_lowercase();
            match h.as_str() {
                // Deliberately NEVER map "account number" — raw account numbers
                // must never be persisted into account labels.
                "account name" | "account" if map.account.is_none() || h == "account name" => {
                    map.account = Some(idx);
                }
                "symbol" | "ticker" | "ticker symbol" => map.symbol = Some(idx),
                "quantity" | "shares" | "qty" | "share quantity" => map.quantity = Some(idx),
                "cost basis total" | "cost basis" | "total cost" | "total cost basis"
                | "book value"
                    if map.cost_basis.is_none() || h.contains("total") =>
                {
                    map.cost_basis = Some(idx);
                }
                _ => {}
            }
        }
        if map.symbol.is_some() && map.quantity.is_some() {
            Some(map)
        } else {
            None
        }
    }
}

fn clean_decimal(raw: &str) -> Option<Decimal> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !matches!(c, '$' | ',' | ' ' | '\u{a0}' | '+'))
        .collect();
    if cleaned.is_empty() || cleaned == "--" || cleaned.eq_ignore_ascii_case("n/a") {
        return None;
    }
    Decimal::from_str(&cleaned).ok()
}

fn is_valid_equity_ticker(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('*').trim();
    if trimmed.is_empty() || trimmed.len() > 10 {
        return None;
    }
    // Normalize brokerage share-class dashes (e.g. `BRK-B` -> `BRK.B`) to match
    // `budget_domain::Ticker::try_new` (`[A-Z.]` only, never digits/CUSIPs).
    let upper = trimmed.to_ascii_uppercase().replace('-', ".");
    if matches!(
        upper.as_str(),
        "CASH"
            | "SPAXX"
            | "FDRXX"
            | "FCASH"
            | "VMFXX"
            | "SWVXX"
            | "CORE"
            | "TOTAL"
            | "PENDING"
            | "USD"
    ) || raw.contains("**")
    {
        return None;
    }
    if !upper.chars().all(|c| c.is_ascii_uppercase() || c == '.')
        || upper.starts_with('.')
        || upper.ends_with('.')
        || !upper.chars().any(|c| c.is_ascii_uppercase())
    {
        return None;
    }
    Some(upper)
}

/// Strip any embedded bank/brokerage account numbers (e.g. `X12345678`,
/// `**1234`, `...1234`, `Checking 12345`, `Brokerage #1234`, `(987654321)`)
/// from an account label before it is written to Postgres. Returns an empty
/// string if `raw` was blank so callers can still enforce non-empty labels.
#[must_use]
pub fn sanitize_account_label(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }
    let kept: Vec<&str> = raw
        .split_whitespace()
        .filter(|tok| {
            let cleaned = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '*');
            if cleaned.is_empty() {
                return false;
            }
            let lower = cleaned.to_ascii_lowercase();
            // Keep well-known retirement plan names like "401k", "403b", "457b", "529".
            if matches!(lower.as_str(), "401k" | "403b" | "457b" | "529") {
                return true;
            }
            let digits = cleaned.chars().filter(char::is_ascii_digit).count();
            // Drop any pure-numeric or `#`-prefixed 4+ digit number (`12345`, `#1234`),
            // Fidelity-style letter + 5+ digits (`X123456`), or masked runs (`**1234`, `XX1234`, `...1234`).
            let pure_num_4plus = digits >= 4 && cleaned.chars().all(|c| c.is_ascii_digit());
            let fidelity_id = cleaned.len() >= 6
                && cleaned
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic())
                && cleaned[1..].chars().all(|c| c.is_ascii_digit());
            let masked =
                (cleaned.contains("**") || lower.contains("xx") || tok.trim().starts_with("..."))
                    && digits >= 2;
            !pure_num_4plus && digits < 6 && !fidelity_id && !masked
        })
        .collect();
    let joined = kept
        .join(" ")
        .trim_matches(|c: char| matches!(c, '-' | ':' | '(' | ')' | '#' | ' '))
        .to_owned();
    if joined.is_empty() {
        "Investment Account".to_owned()
    } else {
        joined
    }
}

/// Infer a sensible `account_type` string from an account label when splitting
/// a multi-account brokerage CSV.
#[must_use]
pub fn infer_account_type(account_label: &str, fallback: &str) -> String {
    let lower = account_label.to_ascii_lowercase();
    if lower.contains("ira")
        || lower.contains("401k")
        || lower.contains("403b")
        || lower.contains("roth")
    {
        "investment".to_owned()
    } else if !fallback.trim().is_empty() {
        fallback.trim().to_owned()
    } else {
        "investment".to_owned()
    }
}

/// Parse either simple `TICKER, SHARES[, COST_BASIS]` lines OR a full
/// multi-column brokerage CSV export into per-account holding lists.
///
/// Duplicate lots for the same `(account, ticker)` are summed with exact
/// `Decimal` arithmetic (`BUDGET-MONEY-1`).
#[must_use]
pub fn parse_brokerage_csv(
    text: &str,
    default_account_label: &str,
    default_account_type: &str,
) -> Vec<ParsedAccountHoldings> {
    let all_lines: Vec<&str> = text.lines().collect();

    // Check first 5 non-empty lines for a brokerage header row.
    let mut header_pos: Option<(usize, BrokerageColumns)> = None;
    let mut non_empty_checked = 0usize;
    for (idx, line) in all_lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        non_empty_checked += 1;
        let fields = split_csv_line(trimmed);
        if let Some(cols) = BrokerageColumns::from_header(&fields) {
            header_pos = Some((idx, cols));
            break;
        }
        if non_empty_checked >= 5 {
            break;
        }
    }

    // Account -> (Ticker -> (total_shares, cost_basis_all_present, total_cost_basis))
    let mut by_account: BTreeMap<String, BTreeMap<String, (Decimal, bool, Decimal)>> =
        BTreeMap::new();
    let mut skipped_by_account: BTreeMap<String, usize> = BTreeMap::new();

    if let Some((hdr_idx, cols)) = header_pos {
        for line in all_lines.iter().skip(hdr_idx + 1) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let fields = split_csv_line(trimmed);
            let get = |i: Option<usize>| -> &str {
                i.and_then(|idx| fields.get(idx))
                    .map_or("", String::as_str)
                    .trim()
            };

            let acct = {
                let raw_acct = get(cols.account);
                let chosen = if raw_acct.is_empty() {
                    default_account_label.trim()
                } else {
                    raw_acct
                };
                sanitize_account_label(chosen)
            };
            let Some(ticker) = is_valid_equity_ticker(get(cols.symbol)) else {
                *skipped_by_account.entry(acct).or_insert(0) += 1;
                continue;
            };
            let Some(shares) = clean_decimal(get(cols.quantity)) else {
                *skipped_by_account.entry(acct).or_insert(0) += 1;
                continue;
            };
            if shares <= Decimal::ZERO {
                *skipped_by_account.entry(acct).or_insert(0) += 1;
                continue;
            }
            let cost_basis = clean_decimal(get(cols.cost_basis));

            let entry = by_account
                .entry(acct)
                .or_default()
                .entry(ticker)
                .or_insert((Decimal::ZERO, true, Decimal::ZERO));
            entry.0 += shares;
            if let Some(cb) = cost_basis {
                entry.2 += cb;
            } else {
                // Never treat a missing lot cost basis as $0 when summing lots.
                entry.1 = false;
            }
        }
    } else {
        // Simple fallback format: `TICKER, SHARES[, COST_BASIS]`
        let acct = sanitize_account_label(default_account_label);
        for line in all_lines {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let fields = split_csv_line(trimmed);
            let Some(raw_ticker) = fields.first().filter(|t| !t.is_empty()) else {
                continue;
            };
            let Some(raw_shares) = fields.get(1).filter(|s| !s.is_empty()) else {
                *skipped_by_account.entry(acct.clone()).or_insert(0) += 1;
                continue;
            };
            let Some(ticker) = is_valid_equity_ticker(raw_ticker) else {
                *skipped_by_account.entry(acct.clone()).or_insert(0) += 1;
                continue;
            };
            let Some(shares) = clean_decimal(raw_shares) else {
                *skipped_by_account.entry(acct.clone()).or_insert(0) += 1;
                continue;
            };
            if shares <= Decimal::ZERO {
                *skipped_by_account.entry(acct.clone()).or_insert(0) += 1;
                continue;
            }
            let cost_basis = fields.get(2).and_then(|c| clean_decimal(c));

            let entry = by_account
                .entry(acct.clone())
                .or_default()
                .entry(ticker)
                .or_insert((Decimal::ZERO, true, Decimal::ZERO));
            entry.0 += shares;
            if let Some(cb) = cost_basis {
                entry.2 += cb;
            } else {
                entry.1 = false;
            }
        }
    }

    by_account
        .into_iter()
        .map(|(account_label, holdings)| {
            let skipped_rows = skipped_by_account.remove(&account_label).unwrap_or(0);
            let positions = holdings
                .into_iter()
                .map(
                    |(ticker, (shares, all_cb_present, cb_sum))| UploadedPositionDto {
                        ticker,
                        shares: shares.normalize().to_string(),
                        cost_basis: all_cb_present.then(|| cb_sum.normalize().to_string()),
                    },
                )
                .collect();
            let account_type = infer_account_type(&account_label, default_account_type);
            ParsedAccountHoldings {
                account_label,
                account_type,
                positions,
                skipped_rows,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn parses_fidelity_multi_account_csv_skipping_cash_and_footers() {
        let csv = "\
Account Number,Account Name,Symbol,Description,Quantity,Last Price,Current Value,Cost Basis Total
X123,Individual Brokerage,SPAXX**,FIDELITY GOVT MONEY MARKET,,$1.00,$1200.00,--
X123,Individual Brokerage,VOO,VANGUARD S&P 500 ETF,12.5,$500.00,\"$6,250.00\",\"$5,400.50\"
X123,Individual Brokerage,AAPL,APPLE INC,10,$200.00,$2000.00,$1500.00
X456,Roth IRA,VTI,VANGUARD TOTAL STOCK,20,$280.00,$5600.00,$4800.00
X456,Roth IRA,VTI,VANGUARD TOTAL STOCK,5.25,$280.00,$1470.00,$1200.00
,Pending Activity,,,,,$0.00,
\"The data and information in this spreadsheet is provided for informational purposes only.\"
";
        let groups = parse_brokerage_csv(csv, "Fallback", "investment");
        assert_eq!(groups.len(), 2);

        let brok = groups
            .iter()
            .find(|g| g.account_label == "Individual Brokerage")
            .unwrap();
        assert_eq!(brok.positions.len(), 2);
        let voo = brok.positions.iter().find(|p| p.ticker == "VOO").unwrap();
        assert_eq!(voo.shares, "12.5");
        assert_eq!(voo.cost_basis.as_deref(), Some("5400.5"));

        // Duplicate VTI lots in Roth IRA are summed cleanly using exact Decimal.
        let roth = groups
            .iter()
            .find(|g| g.account_label == "Roth IRA")
            .unwrap();
        assert_eq!(roth.positions.len(), 1);
        assert_eq!(roth.positions[0].ticker, "VTI");
        assert_eq!(roth.positions[0].shares, "25.25");
        assert_eq!(roth.positions[0].cost_basis.as_deref(), Some("6000"));
    }

    #[test]
    fn parses_simple_paste_format_backwards_compatibly() {
        let paste = "AAPL, 10, 1500.00\nVOO, 4.5\nINVALID_NO_SHARES\n";
        let groups = parse_brokerage_csv(paste, "Brokerage", "investment");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].account_label, "Brokerage");
        assert_eq!(groups[0].positions.len(), 2);
        assert_eq!(groups[0].skipped_rows, 1);
    }

    #[test]
    fn strips_account_numbers_from_brokerage_labels() {
        assert_eq!(
            sanitize_account_label("Individual Brokerage - X12345678"),
            "Individual Brokerage"
        );
        assert_eq!(sanitize_account_label("Roth IRA (987654321)"), "Roth IRA");
        assert_eq!(sanitize_account_label("401k **4321"), "401k");
        assert_eq!(sanitize_account_label("Brokerage #1234"), "Brokerage");
        assert_eq!(sanitize_account_label("Checking 12345"), "Checking");
        assert_eq!(sanitize_account_label(""), "");

        // A CSV with ONLY Account Number (no Account Name) falls back to sanitized label,
        // never leaking the raw account number into account_label. BRK-B normalizes to BRK.B.
        let csv = "Account Number,Symbol,Quantity\nX99887766,BRK-B,10\nX99887766,912828ZT0,5\n";
        let groups = parse_brokerage_csv(csv, "Brokerage X99887766", "investment");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].account_label, "Brokerage");
        assert!(!groups[0].account_label.contains("99887766"));
        assert_eq!(groups[0].positions.len(), 1);
        assert_eq!(groups[0].positions[0].ticker, "BRK.B");
    }
}
