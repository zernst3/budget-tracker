//! Bank and credit-card CSV statement importer with deterministic deduplication
//! (`BUDGET-MONEY-1`, `BUDGET-CUTOVER-1`, `BUDGET-STATUS-DRIVES-INCLUSION-1`,
//! `BUDGET-TRANSFER-EXCLUDE-1`, `BUDGET-POINTS-INCOME-1`).
//!
//! Designed as a $0, zero-Plaid-approval ingestion path for local-only use:
//! drop monthly/weekly CSV exports from any bank or credit card into
//! `./imports/bank/` (or `CSV_IMPORT_DIR`) and scan. Imported settled rows land
//! uncategorized in the `/pending` triage inbox so all 5 treatments (Pay
//! directly, Pay from savings, Spread over N months, Transfer, Count as income)
//! work identically to Plaid.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{Datelike, NaiveDate, TimeZone, Utc};
use rust_decimal::Decimal;
use uuid::Uuid;

use budget_domain::enums::{TransactionSource, TransactionStatus};
use budget_domain::error::DomainError;
use budget_domain::ids::{TransactionId, UserId};
use budget_domain::money::Money;
use budget_domain::repositories::{MonthRepository, TransactionRepository, UserRepository};
use budget_domain::transaction::Transaction;

use crate::error::ServiceError;
use crate::month_lifecycle::MonthLifecycleService;

/// Stable v5 UUID namespace for deterministic CSV transaction dedup keys.
const CSV_DEDUP_NAMESPACE: Uuid = Uuid::from_bytes([
    0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
]);

/// One parsed, normalized bank/card CSV row ready for dedup & persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBankRow {
    pub date: NaiveDate,
    pub description: String,
    /// Signed amount in internal convention: negative = expense, positive = inflow.
    pub amount: Money,
    /// Optional suggestion-only category hint (`TRANSFER_OUT`, `INCOME_OTHER_INCOME`),
    /// never auto-applied (`BUDGET-TRANSFER-EXCLUDE-1`, `BUDGET-POINTS-INCOME-1`).
    pub suggested_category_hint: Option<String>,
    /// Deterministic dedup key persisted into `transactions.plaid_transaction_id`
    /// (`"csv:<uuid-v5>"`), leveraging the existing DB unique constraint with
    /// zero schema migrations.
    pub dedup_key: String,
}

/// Output of parsing a single CSV text buffer.
#[derive(Debug, Clone, Default)]
pub struct BankCsvParseReport {
    pub rows: Vec<ParsedBankRow>,
    pub skipped_pending: usize,
    pub skipped_malformed: usize,
}

/// Outcome of importing one or more CSV statements into Postgres.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CsvImportSummary {
    pub imported: usize,
    pub skipped_duplicates: usize,
    pub skipped_before_cutover: usize,
    pub skipped_pending: usize,
    pub skipped_malformed: usize,
}

/// RFC-4180 compliant single-line CSV field splitter (handles quoted fields
/// containing commas, leading whitespace before quotes, and `""` escaped quotes).
#[must_use]
pub fn split_csv_line(line: &str) -> Vec<String> {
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

/// Exact decimal money parser for CSV cells (strips `$`, commas, whitespace,
/// and converts accounting parentheses `($12.34)` to `-12.34`; `BUDGET-MONEY-1`).
#[must_use]
pub fn parse_csv_money(raw: &str) -> Option<Money> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "-" || trimmed == "--" {
        return None;
    }
    let (negative_parens, inner) =
        if trimmed.starts_with('(') && trimmed.ends_with(')') && trimmed.len() >= 2 {
            (true, &trimmed[1..trimmed.len() - 1])
        } else {
            (false, trimmed)
        };
    let cleaned: String = inner
        .chars()
        .filter(|c| !matches!(c, '$' | ',' | ' ' | '\u{a0}'))
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    let dec = Decimal::from_str(&cleaned).ok()?;
    let signed = if negative_parens && dec.is_sign_positive() {
        -dec
    } else {
        dec
    };
    Some(Money::from_decimal(signed))
}

/// Parse common bank/credit-card CSV date formats (`YYYY-MM-DD`, `MM/DD/YYYY`,
/// `M/D/YYYY`, `MM-DD-YYYY`, `MM/DD/YY`).
#[must_use]
pub fn parse_csv_date(raw: &str) -> Option<NaiveDate> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    for fmt in ["%Y-%m-%d", "%m/%d/%Y", "%-m/%-d/%Y", "%m-%d-%Y", "%m/%d/%y"] {
        if let Ok(d) = NaiveDate::parse_from_str(s, fmt) {
            return Some(d);
        }
    }
    None
}

#[derive(Debug, Default)]
struct ColumnMap {
    date: Option<usize>,
    description: Option<usize>,
    memo: Option<usize>,
    amount: Option<usize>,
    debit: Option<usize>,
    credit: Option<usize>,
    txn_type: Option<usize>,
    status: Option<usize>,
    category: Option<usize>,
}

impl ColumnMap {
    fn from_header(cols: &[String]) -> Option<Self> {
        let mut map = Self::default();
        for (idx, raw) in cols.iter().enumerate() {
            let h = raw
                .trim()
                .trim_start_matches('\u{feff}')
                .to_ascii_lowercase();
            match h.as_str() {
                "transaction date" | "trans. date" | "date" | "post date" | "posting date"
                | "posted date"
                    if map.date.is_none() || h.contains("transaction") || h.contains("post") =>
                {
                    map.date = Some(idx);
                }
                "description"
                | "merchant"
                | "merchant name"
                | "payee"
                | "payee name"
                | "name"
                | "original description"
                    if map.description.is_none() =>
                {
                    map.description = Some(idx);
                }
                "memo" | "notes" | "extended details" if map.memo.is_none() => {
                    map.memo = Some(idx);
                }
                "amount" | "amount (usd)" => map.amount = Some(idx),
                "debit" | "outflow" | "withdrawal" | "charge" => map.debit = Some(idx),
                "credit" | "inflow" | "deposit" => map.credit = Some(idx),
                "type" | "transaction type" => map.txn_type = Some(idx),
                "status" => map.status = Some(idx),
                "category" => map.category = Some(idx),
                _ => {}
            }
        }
        let has_amount = map.amount.is_some() || (map.debit.is_some() || map.credit.is_some());
        if map.date.is_some() && map.description.is_some() && has_amount {
            Some(map)
        } else {
            None
        }
    }
}

/// Mechanically strip bank account numbers, routing/ABA numbers, credit card
/// numbers (including 15-digit Amex and dashed/space-separated cards), glued
/// label+number tokens (`ACCT#123456`, `Card#4321`, `checking_123456`),
/// Fidelity-style account IDs (`X123456`), and masked account references
/// (`**4321`, `...4321`, `XXX1234`) from CSV text BEFORE any data is persisted
/// to Postgres or archived.
#[must_use]
pub fn strip_sensitive_account_info(input: &str) -> String {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    let mut out_tokens: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let lower = tokens[i]
            .trim_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_ascii_lowercase();
        let is_sensitive_label = matches!(
            lower.as_str(),
            "acct" | "account" | "routing" | "aba" | "iban" | "ssn" | "card"
        );
        if is_sensitive_label && i + 1 < tokens.len() {
            let next_clean = tokens[i + 1]
                .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '#' && c != ':')
                .to_ascii_lowercase();
            // "card ending in 1234" or "card ending 1234"
            if next_clean == "ending" {
                if i + 3 < tokens.len()
                    && tokens[i + 2].eq_ignore_ascii_case("in")
                    && looks_like_account_token(tokens[i + 3])
                {
                    out_tokens.push("[REDACTED]".to_owned());
                    i += 4;
                    continue;
                }
                if i + 2 < tokens.len() && looks_like_account_token(tokens[i + 2]) {
                    out_tokens.push("[REDACTED]".to_owned());
                    i += 3;
                    continue;
                }
            }
            // "account # 123456", "account no. 123456", "account number 123456"
            if matches!(next_clean.as_str(), "#" | ":" | "no" | "num" | "number")
                && i + 2 < tokens.len()
                && looks_like_account_token(tokens[i + 2])
            {
                out_tokens.push("[REDACTED]".to_owned());
                i += 3;
                continue;
            }
            if looks_like_account_token(tokens[i + 1]) {
                out_tokens.push("[REDACTED]".to_owned());
                i += 2;
                continue;
            }
        }
        // Space-separated 16-digit Visa/MC/Discover ("4532 1234 5678 9012")
        if i + 3 < tokens.len()
            && is_digit_group(tokens[i], 4)
            && is_digit_group(tokens[i + 1], 4)
            && is_digit_group(tokens[i + 2], 4)
            && is_digit_group(tokens[i + 3], 4)
        {
            out_tokens.push("[REDACTED]".to_owned());
            i += 4;
            continue;
        }
        // Space-separated 15-digit Amex ("3782 822463 10005")
        if i + 2 < tokens.len()
            && is_digit_group(tokens[i], 4)
            && is_digit_group(tokens[i + 1], 6)
            && is_digit_group(tokens[i + 2], 5)
        {
            out_tokens.push("[REDACTED]".to_owned());
            i += 3;
            continue;
        }
        out_tokens.push(scrub_token_numbers(tokens[i]));
        i += 1;
    }

    out_tokens.join(" ")
}

fn is_digit_group(tok: &str, expected_len: usize) -> bool {
    let trimmed = tok.trim_matches(|c: char| matches!(c, ',' | ';' | '.' | '(' | ')'));
    trimmed.len() == expected_len && trimmed.chars().all(|c| c.is_ascii_digit())
}

fn looks_like_account_token(tok: &str) -> bool {
    let cleaned = tok.trim_matches(|c: char| matches!(c, ',' | ';' | '.' | '(' | ')' | '#' | ':'));
    let digit_count = cleaned.chars().filter(char::is_ascii_digit).count();
    let has_mask = cleaned.contains('*')
        || cleaned.to_ascii_lowercase().contains("xx")
        || tok.trim().starts_with("...");
    digit_count >= 4 || (has_mask && digit_count >= 2)
}

/// Scrub glued sensitive prefixes (`ACCT#123456`, `Card#4321`, `checking_123456`),
/// dashed card/routing/account numbers (`4532-1234-5678-9012`, `021-000-021`,
/// `1234-5678`), Fidelity-style account IDs (`X123456`), masked runs
/// (`**4321`, `...4321`, `XXX1234`), and any 6+ digit run inside a token.
fn scrub_token_numbers(tok: &str) -> String {
    let stripped = tok
        .trim_matches(|c: char| matches!(c, ',' | ';' | '.' | '(' | ')' | '#' | ':' | '"' | '\''));
    let lower = stripped.to_ascii_lowercase();

    // Glued label+digits like "acct#123456", "card#4321", "routing:021000021", "checking_123456"
    let glued_prefixes = [
        "acct",
        "account",
        "card",
        "routing",
        "aba",
        "iban",
        "ssn",
        "checking_",
        "savings_",
    ];
    for prefix in glued_prefixes {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits = rest.chars().filter(char::is_ascii_digit).count();
            if digits >= 4 {
                return "[REDACTED]".to_owned();
            }
        }
    }

    let digits_only: usize = stripped.chars().filter(char::is_ascii_digit).count();

    // Pure digit/dash/mask sequences (card numbers, dashed routing/account numbers like 1234-5678, 021-000-021).
    // Valid ISO calendar dates (YYYY-MM-DD, e.g. 2026-12-15) have 8 dashed digits and must NOT be redacted.
    if digits_only >= 8
        && !is_iso_date(stripped)
        && stripped
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '-' | '*' | 'x' | 'X'))
    {
        return "[REDACTED]".to_owned();
    }

    // Masked account/card suffixes: **1234, ***1234, ****1234, XX1234, XXX1234, ...1234
    let trimmed_raw = tok.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')' | '"' | '\''));
    if (trimmed_raw.contains("**")
        || trimmed_raw.to_ascii_lowercase().contains("xx")
        || trimmed_raw.starts_with("..."))
        && digits_only >= 3
    {
        return "[REDACTED]".to_owned();
    }

    // Fidelity-style letter + 5+ digits (e.g., X123456, Z98765432)
    if stripped.len() >= 6
        && stripped
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        && stripped[1..].chars().all(|c| c.is_ascii_digit())
    {
        return "[REDACTED]".to_owned();
    }

    // Any contiguous run of 6+ digits (account/routing/member numbers)
    let mut max_run = 0usize;
    let mut cur_run = 0usize;
    for ch in stripped.chars() {
        if ch.is_ascii_digit() {
            cur_run += 1;
            max_run = max_run.max(cur_run);
        } else {
            cur_run = 0;
        }
    }
    if max_run >= 6 {
        "[REDACTED]".to_owned()
    } else {
        tok.to_owned()
    }
}

/// Return `true` only for exact `YYYY-MM-DD` valid calendar dates in `1900..=2199`
/// so natural-language prompts and CSV descriptions keep ISO dates while dashed
/// account/routing/card numbers (`021-000-021`, `1234-5678`, `2026-99-99`) are still scrubbed.
fn is_iso_date(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let Ok(year) = s[0..4].parse::<i32>() else {
        return false;
    };
    let Ok(month) = s[5..7].parse::<u32>() else {
        return false;
    };
    let Ok(day) = s[8..10].parse::<u32>() else {
        return false;
    };
    (1900..=2199).contains(&year) && NaiveDate::from_ymd_opt(year, month, day).is_some()
}

/// Return true if a CSV column header represents sensitive bank/card account
/// metadata that must be dropped before archiving.
#[must_use]
fn is_sensitive_header(header: &str) -> bool {
    let h = header
        .trim()
        .trim_start_matches('\u{feff}')
        .to_ascii_lowercase();
    matches!(
        h.as_str(),
        "account" | "acct" | "card" | "account_number" | "accountno" | "acctno" | "cardno"
    ) || h.contains("account number")
        || h.contains("account_number")
        || h.contains("account id")
        || h.contains("account #")
        || h.contains("acct number")
        || h.contains("acct #")
        || h.contains("card number")
        || h.contains("card no")
        || h.contains("card #")
        || h.contains("routing")
        || h.contains("aba")
        || h.contains("iban")
        || h.contains("ssn")
}

/// Strip sensitive account/card/routing columns and scrub embedded account
/// numbers from a raw CSV before archiving to `processed/`.
#[must_use]
pub fn sanitize_csv_for_archive(csv_text: &str) -> String {
    // Scan the first 5 non-empty lines to locate the true header row (skipping
    // multi-column bank/brokerage preamble lines).
    let mut sensitive_cols: Vec<usize> = Vec::new();
    let mut checked = 0usize;
    for line in csv_text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        checked += 1;
        let fields = split_csv_line(line);
        let matches: Vec<usize> = fields
            .iter()
            .enumerate()
            .filter(|(_, h)| is_sensitive_header(h))
            .map(|(i, _)| i)
            .collect();
        if !matches.is_empty() {
            sensitive_cols = matches;
            break;
        }
        if checked >= 5 {
            break;
        }
    }

    let mut out_lines = Vec::new();
    for line in csv_text.lines() {
        let fields = split_csv_line(line);
        let kept: Vec<String> = fields
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !sensitive_cols.contains(i))
            .map(|(_, val)| {
                let scrubbed = strip_sensitive_account_info(&val);
                if scrubbed.contains(',') || scrubbed.contains('"') {
                    format!("\"{}\"", scrubbed.replace('"', "\"\""))
                } else {
                    scrubbed
                }
            })
            .collect();
        out_lines.push(kept.join(","));
    }

    out_lines.join("\n")
}

/// Deterministic dedup key incorporating `(account_tag, date, exact_decimal,
/// normalized_description, per_day_occurrence_index)` so two identical charges
/// on the same day both import while overlapping CSV re-exports deduplicate.
#[must_use]
pub fn compute_csv_dedup_key(
    account_tag: &str,
    date: NaiveDate,
    amount: Money,
    description: &str,
    occurrence_index: usize,
) -> String {
    let norm_account = account_tag.trim().to_ascii_lowercase();
    let norm_desc: String = description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let material = format!(
        "{norm_account}|{date}|{}|{norm_desc}|{occurrence_index}",
        amount.as_decimal().normalize()
    );
    let id = Uuid::new_v5(&CSV_DEDUP_NAMESPACE, material.as_bytes());
    format!("{}{id}", budget_domain::transaction::CSV_DEDUP_KEY_PREFIX)
}

/// Infer a suggestion-only category hint (`TRANSFER_OUT` / `INCOME_OTHER_INCOME`)
/// for `/pending` triage auto-select (never auto-applied).
#[must_use]
fn infer_suggestion_hint(description: &str, category_col: &str, amount: Money) -> Option<String> {
    let hay = format!(
        "{} {}",
        description.to_ascii_lowercase(),
        category_col.to_ascii_lowercase()
    );
    if hay.contains("autopay")
        || hay.contains("payment thank you")
        || hay.contains("credit card payment")
        || hay.contains("online payment")
        || hay.contains("transfer")
    {
        return Some("TRANSFER_OUT".to_owned());
    }
    if amount.as_decimal().is_sign_positive()
        && (hay.contains("cashback")
            || hay.contains("cash back")
            || hay.contains("reward")
            || hay.contains("points redemption")
            || hay.contains("statement credit"))
    {
        return Some("INCOME_OTHER_INCOME".to_owned());
    }
    None
}

/// Extract the latest ending cash balance from a checking or savings bank CSV
/// (`BUDGET-MONEY-1`, `BUDGET-CASH-1`).
///
/// Checks in order:
/// 1. Preamble summary lines containing `"ending balance"` (e.g. Bank of America
///    `Ending balance as of 12/07/2026,,"4,250.55"`).
/// 2. Transaction rows with a `Running Bal.` / `Running Balance` / `Balance`
///    column, taking the balance from the latest-dated row.
///
/// Credit-card CSVs without a running/ending balance column return `None` so
/// card balances are never mistaken for cash.
#[must_use]
pub fn extract_bank_csv_ending_balance(csv_text: &str) -> Option<Money> {
    let text = csv_text.trim_start_matches('\u{feff}');
    let lines: Vec<&str> = text.lines().collect();

    // 1. Look for an explicit "Ending balance" summary row in the preamble.
    for line in lines.iter().take(15) {
        let lower = line.to_ascii_lowercase();
        if lower.contains("ending balance") {
            let fields = split_csv_line(line);
            if let Some(bal) = fields.iter().rev().find_map(|f| parse_csv_money(f)) {
                return Some(bal);
            }
        }
    }

    // 2. Locate the transaction header and check for a Running Balance / Balance column.
    let mut hdr_idx: Option<usize> = None;
    let mut date_col: Option<usize> = None;
    let mut bal_col: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate().take(20) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields = split_csv_line(trimmed);
        if let Some(map) = ColumnMap::from_header(&fields) {
            hdr_idx = Some(idx);
            date_col = map.date;
            for (c_idx, raw) in fields.iter().enumerate() {
                let h = raw.trim().to_ascii_lowercase();
                if matches!(
                    h.as_str(),
                    "running bal."
                        | "running bal"
                        | "running balance"
                        | "balance"
                        | "ending balance"
                ) {
                    bal_col = Some(c_idx);
                    break;
                }
            }
            break;
        }
    }

    let (Some(h_idx), Some(d_col), Some(b_col)) = (hdr_idx, date_col, bal_col) else {
        return None;
    };

    // Walk transaction rows and keep the Running Balance from the latest date.
    // Determine whether the file is chronological (ascending) or reverse-chronological
    // (descending) so ties on the latest date pick the final balance of that day.
    let mut parsed: Vec<(NaiveDate, Money)> = Vec::new();
    for line in lines.iter().skip(h_idx + 1) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields = split_csv_line(trimmed);
        let date = fields.get(d_col).and_then(|s| parse_csv_date(s));
        let bal = fields.get(b_col).and_then(|s| parse_csv_money(s));
        if let (Some(d), Some(b)) = (date, bal) {
            parsed.push((d, b));
        }
    }
    if parsed.is_empty() {
        return None;
    }

    let is_descending = parsed.first().map(|(d, _)| *d) > parsed.last().map(|(d, _)| *d);
    if is_descending {
        // First row with the maximum date is the latest balance of that day.
        let max_date = parsed.iter().map(|(d, _)| *d).max()?;
        parsed
            .into_iter()
            .find(|(d, _)| *d == max_date)
            .map(|(_, b)| b)
    } else {
        // Last row with the maximum date is the latest balance of that day.
        let max_date = parsed.iter().map(|(d, _)| *d).max()?;
        parsed
            .into_iter()
            .rev()
            .find(|(d, _)| *d == max_date)
            .map(|(_, b)| b)
    }
}

/// Parse raw bank/credit-card CSV text into normalized rows.
///
/// `account_tag` identifies the source file/account (e.g. `"chase_sapphire"`)
/// so identical charges on different cards do not collide in deduplication.
#[must_use]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub fn parse_bank_csv(csv_text: &str, account_tag: &str) -> BankCsvParseReport {
    let mut report = BankCsvParseReport::default();
    let mut lines = csv_text.lines().peekable();

    // Locate the header row (tolerates 1-3 bank preamble/title rows).
    let mut cols_opt = None;
    for line in lines.by_ref() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields = split_csv_line(trimmed);
        if let Some(map) = ColumnMap::from_header(&fields) {
            cols_opt = Some(map);
            break;
        }
    }
    let Some(cols) = cols_opt else {
        return report;
    };

    // Track per-(date, amount, normalized_desc) occurrence count within this CSV.
    let mut seen_counts: HashMap<(NaiveDate, String, String), usize> = HashMap::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields = split_csv_line(trimmed);
        let get = |idx: Option<usize>| -> &str {
            idx.and_then(|i| fields.get(i))
                .map_or("", String::as_str)
                .trim()
        };

        // BUDGET-STATUS-DRIVES-INCLUSION-1: skip pending rows.
        let status = get(cols.status).to_ascii_lowercase();
        if status.contains("pending") {
            report.skipped_pending += 1;
            continue;
        }

        let Some(date) = parse_csv_date(get(cols.date)) else {
            report.skipped_malformed += 1;
            continue;
        };

        let base_desc = get(cols.description);
        let memo = get(cols.memo);
        let raw_description = if !memo.is_empty()
            && !base_desc
                .to_ascii_lowercase()
                .contains(&memo.to_ascii_lowercase())
        {
            format!("{base_desc} — {memo}")
        } else {
            base_desc.to_owned()
        };
        // Mechanically strip bank account / routing / card numbers BEFORE the
        // row ever reaches dedup hashing or Postgres.
        let description = strip_sensitive_account_info(&raw_description);
        if description.trim().is_empty() {
            report.skipped_malformed += 1;
            continue;
        }

        let amount_opt = if let Some(amt_idx) = cols.amount {
            parse_csv_money(get(Some(amt_idx))).map(|m| {
                let ty = get(cols.txn_type).to_ascii_lowercase();
                // Flip positive outflows on credit-card / bank exports whose
                // `Type` explicitly says Sale/Purchase/Debit/Fee/Withdrawal;
                // never flip a negative checking-account bill payment into an inflow.
                let should_flip = (matches!(
                    ty.as_str(),
                    "sale" | "purchase" | "debit" | "fee" | "withdrawal" | "ach debit"
                ) && m.as_decimal().is_sign_positive())
                    || (matches!(ty.as_str(), "credit" | "return" | "refund" | "deposit")
                        && m.as_decimal().is_sign_negative());
                if should_flip { -m } else { m }
            })
        } else {
            let debit = parse_csv_money(get(cols.debit));
            let credit = parse_csv_money(get(cols.credit));
            match (debit, credit) {
                (Some(d), _) if !d.is_zero() => Some(if d.as_decimal().is_sign_positive() {
                    -d
                } else {
                    d
                }),
                (_, Some(c)) if !c.is_zero() => Some(if c.as_decimal().is_sign_negative() {
                    -c
                } else {
                    c
                }),
                _ => None,
            }
        };

        let Some(amount) = amount_opt else {
            report.skipped_malformed += 1;
            continue;
        };

        let norm_desc: String = description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        let count_key = (date, amount.as_decimal().normalize().to_string(), norm_desc);
        let occurrence = {
            let entry = seen_counts.entry(count_key).or_insert(0);
            let idx = *entry;
            *entry += 1;
            idx
        };

        let clean_account_tag = strip_sensitive_account_info(account_tag);
        let dedup_key =
            compute_csv_dedup_key(&clean_account_tag, date, amount, &description, occurrence);
        let suggested_category_hint =
            infer_suggestion_hint(&description, get(cols.category), amount);

        report.rows.push(ParsedBankRow {
            date,
            description,
            amount,
            suggested_category_hint,
            dedup_key,
        });
    }

    report
}

/// Application service that imports parsed bank/card CSV statements into
/// Postgres with cutover enforcement (`BUDGET-CUTOVER-1`) and deduplication.
pub struct CsvImportService {
    users: Arc<dyn UserRepository>,
    months: Arc<dyn MonthRepository>,
    transactions: Arc<dyn TransactionRepository>,
    lifecycle: Arc<MonthLifecycleService>,
}

impl CsvImportService {
    #[must_use]
    pub fn new(
        users: Arc<dyn UserRepository>,
        months: Arc<dyn MonthRepository>,
        transactions: Arc<dyn TransactionRepository>,
        lifecycle: Arc<MonthLifecycleService>,
    ) -> Self {
        Self {
            users,
            months,
            transactions,
            lifecycle,
        }
    }

    /// Parse and import a single CSV buffer for `user_id`, respecting
    /// `user.tracking_start_date` and deduplicating against existing rows.
    ///
    /// # Errors
    /// [`ServiceError::Domain`] if the user is missing, no month row can be
    /// resolved/initialized, or persistence fails.
    /// Import a single bank/card CSV string for `user_id` without linking a
    /// specific account (`account_id = None`).
    ///
    /// # Errors
    /// Returns [`ServiceError`] on unknown user or repository failure.
    pub async fn import_csv_text(
        &self,
        user_id: UserId,
        account_tag: &str,
        csv_text: &str,
    ) -> Result<CsvImportSummary, ServiceError> {
        self.import_csv_text_for_account(user_id, account_tag, csv_text, None)
            .await
    }

    /// Import a single bank/card CSV string for `user_id`, optionally tying
    /// every newly imported row to `account_id` (e.g. auto-detected bank + last-4).
    ///
    /// # Errors
    /// Returns [`ServiceError`] on unknown user or repository failure.
    pub async fn import_csv_text_for_account(
        &self,
        user_id: UserId,
        account_tag: &str,
        csv_text: &str,
        account_id: Option<budget_domain::ids::AccountId>,
    ) -> Result<CsvImportSummary, ServiceError> {
        let user = self
            .users
            .find_by_id(user_id)
            .await?
            .ok_or_else(|| DomainError::Invariant(format!("user {user_id} not found")))?;

        let mut parsed = parse_bank_csv(csv_text, account_tag);
        // Sort oldest-first so standard reverse-chronological bank CSVs advance
        // `MonthLifecycleService::ensure_current_month` cleanly in calendar order.
        parsed.rows.sort_by_key(|r| r.date);
        let mut summary = CsvImportSummary {
            skipped_pending: parsed.skipped_pending,
            skipped_malformed: parsed.skipped_malformed,
            ..CsvImportSummary::default()
        };

        for row in parsed.rows {
            // BUDGET-CUTOVER-1: never import transactions dated before tracking_start_date.
            if row.date < user.tracking_start_date {
                summary.skipped_before_cutover += 1;
                continue;
            }

            if self
                .transactions
                .find_by_plaid_transaction_id(&row.dedup_key)
                .await?
                .is_some()
            {
                summary.skipped_duplicates += 1;
                continue;
            }

            // Ensure target (year, month) exists (lazy idempotent init).
            let month_id = if let Some(m) = self
                .months
                .find_by_year_month(user_id, row.date.year(), row.date.month().cast_signed())
                .await?
            {
                m.id
            } else {
                let target_utc = row
                    .date
                    .and_hms_opt(12, 0, 0)
                    .map_or_else(Utc::now, |ndt| Utc.from_utc_datetime(&ndt));
                let ensured = self
                    .lifecycle
                    .ensure_current_month(user_id, target_utc)
                    .await?;
                if ensured.year == row.date.year()
                    && ensured.month == row.date.month().cast_signed()
                {
                    ensured.id
                } else {
                    self.months
                        .find_by_year_month(
                            user_id,
                            row.date.year(),
                            row.date.month().cast_signed(),
                        )
                        .await?
                        .ok_or_else(|| {
                            DomainError::Invariant(format!(
                                "no month row for CSV transaction dated {}",
                                row.date
                            ))
                        })?
                        .id
                }
            };

            let now = Utc::now();
            let txn = Transaction {
                id: TransactionId::generate(),
                user_id,
                month_id,
                category_id: None,
                account_id,
                date: row.date,
                amount: row.amount,
                description: row.description,
                source: TransactionSource::Manual,
                plaid_transaction_id: Some(row.dedup_key),
                status: TransactionStatus::Settled,
                income_kind: None,
                is_rollover: false,
                is_fund_draw: false,
                is_carryover_correction: false,
                split_parent_id: None,
                held_label: None,
                local_name: None,
                matched_transaction_id: None,
                comment: None,
                is_transfer: false,
                plaid_category: row.suggested_category_hint,
                created_at: now,
                updated_at: now,
            };

            self.transactions.save(&txn, None).await?;
            summary.imported += 1;
        }

        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn parses_chase_style_csv_with_quoted_commas_pending_skip_and_suggestions() {
        let csv = "\
Transaction Date,Post Date,Description,Category,Type,Amount,Status
01/05/2027,01/06/2027,\"TRADER JOE'S #123, NY\",Groceries,Sale,-48.25,Posted
01/06/2027,01/06/2027,PAYMENT THANK YOU - WEB,,Payment,500.00,Posted
01/07/2027,01/07/2027,Cashback Rewards Redemption,,Credit,25.00,Posted
01/08/2027,01/08/2027,Pending Coffee,,Sale,-5.00,Pending
";
        let report = parse_bank_csv(csv, "chase");
        assert_eq!(report.skipped_pending, 1);
        assert_eq!(report.skipped_malformed, 0);
        assert_eq!(report.rows.len(), 3);

        assert_eq!(report.rows[0].description, "TRADER JOE'S #123, NY");
        assert_eq!(report.rows[0].amount, Money::from_minor(-4_825));
        assert_eq!(report.rows[0].suggested_category_hint, None);

        assert_eq!(report.rows[1].amount, Money::from_minor(50_000));
        assert_eq!(
            report.rows[1].suggested_category_hint.as_deref(),
            Some("TRANSFER_OUT")
        );

        assert_eq!(report.rows[2].amount, Money::from_minor(2_500));
        assert_eq!(
            report.rows[2].suggested_category_hint.as_deref(),
            Some("INCOME_OTHER_INCOME")
        );
    }

    #[test]
    fn parses_split_debit_credit_columns_and_distinguishes_two_same_day_coffees() {
        let csv = "\
Date,Merchant,Debit,Credit
2027-01-10,Starbucks,$5.50,
2027-01-10,Starbucks,$5.50,
2027-01-11,Employer Direct Deposit,,\"$2,500.00\"
";
        let r1 = parse_bank_csv(csv, "checking");
        assert_eq!(r1.rows.len(), 3);
        assert_eq!(r1.rows[0].amount, Money::from_minor(-550));
        assert_eq!(r1.rows[1].amount, Money::from_minor(-550));
        assert_eq!(r1.rows[2].amount, Money::from_minor(250_000));

        // Two identical coffees on the same day get DISTINCT dedup keys...
        assert_ne!(r1.rows[0].dedup_key, r1.rows[1].dedup_key);

        // ...and re-exporting an overlapping CSV yields the EXACT SAME keys!
        let r2 = parse_bank_csv(csv, "checking");
        assert_eq!(r1.rows[0].dedup_key, r2.rows[0].dedup_key);
        assert_eq!(r1.rows[1].dedup_key, r2.rows[1].dedup_key);
    }

    #[test]
    fn flips_positive_sale_type_and_handles_accounting_parens() {
        let csv = "\
Date,Description,Type,Amount
2027-01-12,Piano Store,Purchase,3000.00
2027-01-13,Bookstore,,($19.99)
";
        let report = parse_bank_csv(csv, "amex");
        assert_eq!(report.rows.len(), 2);
        assert_eq!(report.rows[0].amount, Money::from_minor(-300_000));
        assert_eq!(report.rows[1].amount, Money::from_minor(-1_999));
    }

    #[test]
    fn strips_bank_account_routing_and_card_numbers_before_persistence_and_archive() {
        let csv = "\
Preamble,Exported,2027-01-20
Account Number,Date,Description,Amount
9876543210,2027-01-15,ACH ACCT#123456 Account No. 654321 Routing 021-000-021,-250.00
9876543210,2027-01-16,Card ending 4321 Amex 3782 822463 10005 **4321 ...9876 4532-1234-5678-9012.,-6.50
";
        let report = parse_bank_csv(csv, "bank");
        assert_eq!(report.rows.len(), 2);
        for row in &report.rows {
            assert!(!row.description.contains("123456"));
            assert!(!row.description.contains("654321"));
            assert!(!row.description.contains("021-000-021"));
            assert!(!row.description.contains("4321"));
            assert!(!row.description.contains("822463"));
            assert!(!row.description.contains("9876"));
            assert!(!row.description.contains("4532-1234-5678-9012"));
        }

        let archived = sanitize_csv_for_archive(csv);
        assert!(!archived.contains("Account Number"));
        assert!(!archived.contains("9876543210"));
        assert!(!archived.contains("021-000-021"));
        assert!(!archived.contains("4532-1234-5678-9012"));
        assert!(archived.contains("Amex"));
    }

    #[test]
    fn preserves_iso_dates_while_scrubbing_dashed_account_numbers() {
        let prompt = "Add a $450 placeholder on 2026-12-15 ACCT#99887766 routing 021-000-021 card 4532-1234-5678-9012 id 1234-5678";
        let scrubbed = strip_sensitive_account_info(prompt);
        assert!(
            scrubbed.contains("2026-12-15"),
            "ISO date must not be redacted: {scrubbed}"
        );
        assert!(!scrubbed.contains("99887766"));
        assert!(!scrubbed.contains("021-000-021"));
        assert!(!scrubbed.contains("4532-1234-5678-9012"));
        assert!(!scrubbed.contains("1234-5678"));

        // Invalid month/day 8-digit dashed strings that are NOT valid calendar dates
        // must still be redacted as potential account numbers.
        let fake_date = strip_sensitive_account_info("ref 2026-99-99");
        assert!(!fake_date.contains("2026-99-99"));
    }

    #[test]
    fn parses_synchrony_merchant_name_and_bofa_preamble_formats() {
        let synchrony_csv = "\
Transaction Date,Post Date,Reference Number,Merchant Name,Category,Type,Amount
12/02/2026,12/03/2026,REF998877,TRADER JOES #540,Groceries,Sale,-64.25
12/04/2026,12/05/2026,REF998878,ONLINE PAYMENT THANK YOU,,Payment,250.00
";
        let report = parse_bank_csv(synchrony_csv, "bank");
        assert_eq!(report.rows.len(), 2);
        assert_eq!(report.rows[0].amount, Money::from_minor(-6_425));
        assert!(report.rows[0].description.contains("TRADER JOES"));
        assert_eq!(report.rows[1].amount, Money::from_minor(25_000));
        assert_eq!(
            report.rows[1].suggested_category_hint.as_deref(),
            Some("TRANSFER_OUT")
        );

        let bofa_checking_csv = "\
Description,,Summary Amt.
Beginning balance as of 12/01/2026,,\"5,100.00\"

Date,Description,Amount,Running Bal.
12/01/2026,Beginning balance as of 12/01/2026,,\"5,100.00\"
12/02/2026,CON EDISON BILL PAY,\"-142.80\",\"4,957.20\"
";
        let bofa_report = parse_bank_csv(bofa_checking_csv, "bank");
        assert_eq!(bofa_report.rows.len(), 1);
        assert_eq!(bofa_report.rows[0].amount, Money::from_minor(-14_280));
        assert_eq!(bofa_report.rows[0].description, "CON EDISON BILL PAY");

        let payee_name_csv = "Posted Date,Payee Name,Amount\n12/03/2026,SPOTIFY USA,-18.99\n";
        let payee_report = parse_bank_csv(payee_name_csv, "bank");
        assert_eq!(payee_report.rows.len(), 1);
        assert_eq!(payee_report.rows[0].amount, Money::from_minor(-1_899));
        assert_eq!(payee_report.rows[0].description, "SPOTIFY USA");
    }

    #[test]
    fn extract_bank_csv_ending_balance_reads_bofa_summary_or_running_bal_and_skips_cards() {
        let bofa_with_ending = "\
Description,,Summary Amt.
Beginning balance as of 12/01/2026,,\"5,100.00\"
Ending balance as of 12/07/2026,,\"4,250.55\"

Date,Description,Amount,Running Bal.
12/01/2026,Beginning balance as of 12/01/2026,,\"5,100.00\"
12/02/2026,CON EDISON BILL PAY,\"-142.80\",\"4,957.20\"
";
        assert_eq!(
            extract_bank_csv_ending_balance(bofa_with_ending),
            Some(Money::from_minor(425_055))
        );

        let running_only = "\
Date,Description,Amount,Running Bal.
12/01/2026,Opening,,\"5,100.00\"
12/02/2026,GROCERY,\"-50.00\",\"5,050.00\"
12/02/2026,COFFEE,\"-5.25\",\"5,044.75\"
";
        assert_eq!(
            extract_bank_csv_ending_balance(running_only),
            Some(Money::from_minor(504_475))
        );

        let credit_card = "Posted Date,Payee Name,Amount\n12/03/2026,SPOTIFY USA,-18.99\n";
        assert_eq!(extract_bank_csv_ending_balance(credit_card), None);
    }
}
