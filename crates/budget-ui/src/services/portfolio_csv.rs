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
    /// Optional cash / money-market / Bank Deposit Program balance summed
    /// from cash rows in the same paste/CSV (`BUDGET-MONEY-1` exact Decimal).
    pub cash_balance: Option<String>,
    /// Number of non-equity/footer/blank rows skipped during parsing.
    pub skipped_rows: usize,
}

/// Split a delimited line — auto-detecting tab-separated (`\t`) web-table
/// copy-pastes (Morgan Stanley Online, Fidelity web tables) or RFC-4180 CSV.
#[must_use]
fn split_csv_line(line: &str) -> Vec<String> {
    let line = line.trim_start_matches('\u{feff}');
    if line.contains('\t') {
        return line
            .split('\t')
            .map(|s| s.trim().trim_start_matches('\u{feff}').to_owned())
            .collect();
    }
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
    description: Option<usize>,
    quantity: Option<usize>,
    cost_basis: Option<usize>,
    market_value: Option<usize>,
}

/// Normalize a CSV header cell for resilient cross-broker matching:
/// strips BOM, lowercases, collapses whitespace, and strips trailing `($)` / `(%)`.
fn normalize_header(raw: &str) -> String {
    let base = raw
        .trim()
        .trim_start_matches('\u{feff}')
        .to_ascii_lowercase();
    let collapsed: String = base.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_end_matches(" ($)")
        .trim_end_matches("($)")
        .trim_end_matches(" (%)")
        .trim_end_matches("(%)")
        .trim()
        .to_owned()
}

impl BrokerageColumns {
    fn from_header(cols: &[String]) -> Option<Self> {
        let mut map = Self::default();
        for (idx, raw) in cols.iter().enumerate() {
            let h = normalize_header(raw);
            if h.is_empty() {
                continue;
            }
            // Deliberately NEVER map "account number" — raw account numbers
            // must never be persisted into account labels.
            if matches!(
                h.as_str(),
                "account name" | "account" | "account nickname" | "account description"
            ) && (map.account.is_none() || h == "account name")
            {
                map.account = Some(idx);
            } else if matches!(
                h.as_str(),
                "symbol"
                    | "symbol / cusip"
                    | "symbol/cusip"
                    | "symbol / ticker"
                    | "symbol/ticker"
                    | "ticker"
                    | "ticker symbol"
                    | "security symbol"
                    | "cusip / symbol"
            ) || (map.symbol.is_none()
                && (h.starts_with("symbol ") || h.starts_with("ticker ")))
            {
                map.symbol = Some(idx);
            } else if matches!(
                h.as_str(),
                "description"
                    | "security"
                    | "security description"
                    | "investment"
                    | "investment name"
                    | "fund name"
                    | "name"
            ) && map.description.is_none()
            {
                map.description = Some(idx);
            } else if matches!(
                h.as_str(),
                "quantity"
                    | "shares"
                    | "qty"
                    | "qty (quantity)"
                    | "share quantity"
                    | "shares/par"
                    | "qty/face value"
                    | "units"
                    | "no. of shares"
                    | "number of shares"
            ) || (map.quantity.is_none()
                && (h.starts_with("qty (")
                    || h.starts_with("quantity (")
                    || h.starts_with("shares (")))
            {
                map.quantity = Some(idx);
            } else if (matches!(
                h.as_str(),
                "cost basis total"
                    | "cost basis"
                    | "total cost"
                    | "total cost basis"
                    | "book value"
                    | "cost"
                    | "average cost basis"
            ) || h.starts_with("cost basis")
                || h.starts_with("total cost"))
                && !h.contains("per share")
                && !h.contains("avg")
                && (map.cost_basis.is_none() || h.contains("total"))
            {
                map.cost_basis = Some(idx);
            } else if (matches!(
                h.as_str(),
                "market value"
                    | "mkt val (market value)"
                    | "mkt val"
                    | "current value"
                    | "value"
                    | "balance"
                    | "total value"
            ) || h.starts_with("mkt val")
                || h.starts_with("market value")
                || h.starts_with("current value"))
                && (map.market_value.is_none()
                    || h.contains("market")
                    || h.contains("current")
                    || h.contains("mkt val"))
            {
                map.market_value = Some(idx);
            }
        }
        // Standard exports have Symbol + Quantity; 401(k) CIT exports occasionally
        // have Description + Quantity without a Symbol column.
        if (map.symbol.is_some() || map.description.is_some()) && map.quantity.is_some() {
            Some(map)
        } else {
            None
        }
    }
}

fn is_cash_or_sweep_row(symbol_raw: &str, desc_raw: &str) -> bool {
    let sym = symbol_raw.trim().trim_end_matches('*').to_ascii_uppercase();
    let sym_lower = sym.to_ascii_lowercase();
    let desc = desc_raw.trim().to_ascii_lowercase();
    matches!(
        sym.as_str(),
        "CASH" | "SPAXX" | "FDRXX" | "FCASH" | "VMFXX" | "SWVXX" | "CORE" | "USD" | "BDP" | "MSBNK"
    ) || sym_lower.contains("cash & cash")
        || sym_lower.contains("cash and cash")
        || desc.contains("bank deposit program")
        || desc.contains("money market")
        || desc.contains("cash sweep")
        || desc.contains("cash & cash")
        || desc == "cash"
}

fn is_summary_or_footer_row(symbol_raw: &str, desc_raw: &str) -> bool {
    let sym = symbol_raw.trim().to_ascii_lowercase();
    let desc = desc_raw.trim().to_ascii_lowercase();
    sym.contains("account total")
        || sym.contains("positions total")
        || sym.contains("pending activity")
        || sym == "total"
        || sym.starts_with("total ")
        || desc.contains("account total")
        || desc.contains("pending activity")
        || desc == "total"
        || desc.starts_with("total ")
}

/// Derive a deterministic 1–10 uppercase ASCII ticker from a fund description
/// when a workplace 401(k) / CIT export omits a standard equity ticker (or uses
/// a numeric plan code / CUSIP). Returns `None` if no letters exist.
fn derive_plan_fund_ticker(desc_raw: &str) -> Option<String> {
    let letters: String = desc_raw
        .chars()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase())
        .take(10)
        .collect();
    if letters.len() >= 3 {
        Some(letters)
    } else {
        None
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
            // Preserve intentional bullet-masked 3–5 digit account identifiers
            // produced by `format_institution_mask_label` (e.g. `••••3329`,
            // `••••85966`, `••••771`) so distinct accounts at the same bank
            // never collide, while still stripping all raw account numbers.
            if let Some(rest) = tok.strip_prefix("••••")
                && (3..=5).contains(&rest.len())
                && rest.chars().all(|c| c.is_ascii_digit())
            {
                return true;
            }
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
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub fn parse_brokerage_csv(
    text: &str,
    default_account_label: &str,
    default_account_type: &str,
) -> Vec<ParsedAccountHoldings> {
    // Account -> (Ticker -> (total_shares, cost_basis_all_present, total_cost_basis, total_market_value))
    type LotAcc = (Decimal, bool, Decimal, Decimal);

    let text = text.trim_start_matches('\u{feff}');
    let all_lines: Vec<&str> = text.lines().collect();

    // Check first 40 non-empty lines for a brokerage header row (Morgan Stanley
    // "Holdings Ungrouped" and Schwab exports include multi-line metadata preambles).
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
        if non_empty_checked >= 40 {
            break;
        }
    }

    let mut by_account: BTreeMap<String, BTreeMap<String, LotAcc>> = BTreeMap::new();
    let mut cash_by_account: BTreeMap<String, Decimal> = BTreeMap::new();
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
            let raw_sym = get(cols.symbol);
            let raw_desc = get(cols.description);
            if is_summary_or_footer_row(raw_sym, raw_desc) {
                *skipped_by_account.entry(acct).or_insert(0) += 1;
                continue;
            }
            if is_cash_or_sweep_row(raw_sym, raw_desc)
                && let Some(cash_val) = clean_decimal(get(cols.market_value))
                    .or_else(|| clean_decimal(get(cols.quantity)))
                && cash_val >= Decimal::ZERO
            {
                *cash_by_account.entry(acct).or_insert(Decimal::ZERO) += cash_val;
                continue;
            }
            let Some(shares) = clean_decimal(get(cols.quantity)) else {
                *skipped_by_account.entry(acct).or_insert(0) += 1;
                continue;
            };
            if shares <= Decimal::ZERO {
                *skipped_by_account.entry(acct).or_insert(0) += 1;
                continue;
            }
            let Some(ticker) =
                is_valid_equity_ticker(raw_sym).or_else(|| derive_plan_fund_ticker(raw_desc))
            else {
                *skipped_by_account.entry(acct).or_insert(0) += 1;
                continue;
            };
            let cost_basis = clean_decimal(get(cols.cost_basis));
            let market_value = clean_decimal(get(cols.market_value)).filter(|v| *v > Decimal::ZERO);

            let entry = by_account
                .entry(acct)
                .or_default()
                .entry(ticker)
                .or_insert((Decimal::ZERO, true, Decimal::ZERO, Decimal::ZERO));
            entry.0 += shares;
            if let Some(cb) = cost_basis {
                entry.2 += cb;
            } else {
                // Never treat a missing lot cost basis as $0 when summing lots.
                entry.1 = false;
            }
            if let Some(mv) = market_value {
                entry.3 += mv;
            }
        }
    } else {
        // Simple fallback format: `TICKER, SHARES[, COST_BASIS]` or whitespace-separated
        // Morgan Stanley / PDF copy-paste (`TICKER  SHARES  [COST_BASIS]`).
        let acct = sanitize_account_label(default_account_label);
        for line in all_lines {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let fields = if trimmed.contains(',') || trimmed.contains('\t') {
                split_csv_line(trimmed)
            } else {
                trimmed.split_whitespace().map(ToOwned::to_owned).collect()
            };
            let Some(raw_ticker) = fields.first().filter(|t| !t.is_empty()) else {
                continue;
            };
            if is_cash_or_sweep_row(raw_ticker, trimmed)
                && let Some(cash_val) = fields.iter().rev().find_map(|f| clean_decimal(f))
                && cash_val >= Decimal::ZERO
            {
                *cash_by_account.entry(acct.clone()).or_insert(Decimal::ZERO) += cash_val;
                continue;
            }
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
                .or_insert((Decimal::ZERO, true, Decimal::ZERO, Decimal::ZERO));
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
            let cash_balance = cash_by_account
                .remove(&account_label)
                .map(|c| c.normalize().to_string());
            let positions = holdings
                .into_iter()
                .map(|(ticker, (shares, all_cb_present, cb_sum, mv_sum))| {
                    let unit_price = if mv_sum > Decimal::ZERO && shares > Decimal::ZERO {
                        Some((mv_sum / shares).round_dp(6).normalize().to_string())
                    } else {
                        None
                    };
                    UploadedPositionDto {
                        ticker,
                        shares: shares.normalize().to_string(),
                        cost_basis: all_cb_present.then(|| cb_sum.normalize().to_string()),
                        unit_price,
                    }
                })
                .collect();
            let account_type = infer_account_type(&account_label, default_account_type);
            ParsedAccountHoldings {
                account_label,
                account_type,
                positions,
                cash_balance,
                skipped_rows,
            }
        })
        .collect()
}

/// Return a scrubbed diagnostic hint showing the first non-empty header-like
/// line of an unparsed CSV so users can immediately see why a file didn't match.
#[must_use]
pub fn describe_unparsed_csv(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}');
    for line in text.lines().take(20) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields = split_csv_line(trimmed);
        if fields.len() >= 3 {
            let preview: Vec<String> = fields
                .into_iter()
                .take(6)
                .map(|f| {
                    let no_digits: String = f
                        .chars()
                        .map(|c| if c.is_ascii_digit() { '#' } else { c })
                        .collect();
                    no_digits.chars().take(28).collect()
                })
                .collect();
            return format!("detected columns: [{}]", preview.join(", "));
        }
    }
    "no comma- or tab-separated header row found in first 20 lines".to_owned()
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

    #[test]
    fn parses_morgan_stanley_tab_paste_with_bank_deposit_cash_row() {
        let paste = "\
Symbol / CUSIP\tDescription\tQuantity\tPrice\tMarket Value\tTotal Cost
VTI\tVANGUARD TOTAL STOCK MKT ETF\t125.5\t$285.00\t$35,767.50\t$30,100.00
SCHD\tSCHWAB US DIVIDEND EQUITY\t80\t$82.10\t$6,568.00\t$5,900.25
BDP\tBank Deposit Program\t\t$1.00\t$4,250.75\t--
";
        let groups = parse_brokerage_csv(paste, "Morgan Stanley #991827", "investment");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].account_label, "Morgan Stanley");
        assert_eq!(groups[0].positions.len(), 2);
        assert_eq!(groups[0].cash_balance.as_deref(), Some("4250.75"));
        let vti = groups[0]
            .positions
            .iter()
            .find(|p| p.ticker == "VTI")
            .unwrap();
        assert_eq!(vti.shares, "125.5");
        assert_eq!(vti.cost_basis.as_deref(), Some("30100"));
    }

    #[test]
    fn parses_charles_schwab_positions_csv_with_qty_parenthetical_and_cash() {
        let csv = "\
\"Positions for account Roth Contributory IRA ...771 as of 02:30 PM ET, 12/07/2026\"

\"Symbol\",\"Description\",\"Qty (Quantity)\",\"Price\",\"Mkt Val (Market Value)\",\"Cost Basis\",\"Reinvest?\"
\"VOO\",\"VANGUARD S&P 500 ETF\",\"14.25\",\"$520.00\",\"$7,410.00\",\"$6,200.00\",\"Yes\"
\"Cash & Cash Investments\",\"--\",\"--\",\"--\",\"$315.40\",\"--\",\"--\"
\"Account Total\",\"\",\"--\",\"--\",\"$7,725.40\",\"$6,200.00\",\"\"
";
        let groups = parse_brokerage_csv(csv, "Charles Schwab ••••771", "investment");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].account_label, "Charles Schwab ••••771");
        assert_eq!(groups[0].positions.len(), 1);
        assert_eq!(groups[0].positions[0].ticker, "VOO");
        assert_eq!(groups[0].positions[0].shares, "14.25");
        assert_eq!(groups[0].positions[0].cost_basis.as_deref(), Some("6200"));
        assert_eq!(groups[0].cash_balance.as_deref(), Some("315.4"));
    }

    #[test]
    fn parses_morgan_stanley_ungrouped_csv_after_long_metadata_preamble() {
        let csv = "\
Holdings Ungrouped
As of 12/07/2026
Account Name: Individual Brokerage
Account Number: XXX-3329
Total Market Value: $50,000.00
Cash and Equivalents: $1,200.00
Disclaimer line 1
Disclaimer line 2

\"Symbol\",\"Description\",\"Quantity\",\"Price ($)\",\"Market Value ($)\",\"Total Cost ($)\"
\"MSFT\",\"MICROSOFT CORP\",\"25\",\"$430.00\",\"$10,750.00\",\"$8,500.00\"
\"BDP\",\"Bank Deposit Program\",\"\",\"$1.00\",\"$1,200.00\",\"--\"
\"Total\",\"\",\"\",\"\",\"$11,950.00\",\"$8,500.00\"
";
        let groups = parse_brokerage_csv(csv, "Morgan Stanley ••••3329", "investment");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].account_label, "Morgan Stanley ••••3329");
        assert_eq!(groups[0].positions.len(), 1);
        assert_eq!(groups[0].positions[0].ticker, "MSFT");
        assert_eq!(groups[0].positions[0].shares, "25");
        assert_eq!(groups[0].positions[0].cost_basis.as_deref(), Some("8500"));
        assert_eq!(groups[0].cash_balance.as_deref(), Some("1200"));
    }

    #[test]
    fn parses_fidelity_bom_401k_cit_without_standard_ticker() {
        let csv = "\u{feff}\"Account Number\",\"Account Name\",\"Symbol\",\"Description\",\"Quantity\",\"Last Price\",\"Current Value\",\"Cost Basis Total\"\n\
\"85966\",\"401(k) Plan\",\"\",\"VANG INST TR 2055\",\"412.75\",\"$64.20\",\"$26,498.55\",\"$21,000.00\"\n";
        let groups = parse_brokerage_csv(csv, "Fidelity ••••85966", "investment");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].positions.len(), 1);
        assert_eq!(groups[0].positions[0].ticker, "VANGINSTTR");
        assert_eq!(groups[0].positions[0].shares, "412.75");
        assert_eq!(groups[0].positions[0].cost_basis.as_deref(), Some("21000"));
    }
}
