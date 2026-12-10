//! The [`Account`] aggregate — a bank account (`SPEC §3`, `§5`, `§6`).
//!
//! Tracks `BoA` checking / credit card etc., linked via Plaid or entered
//! manually. `plaid_item_id` is optional — an account may exist before being
//! linked, or be manually tracked forever.

use crate::enums::AccountType;
use crate::ids::{AccountId, PlaidItemId, UserId};

/// A bank account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// Stable identity.
    pub id: AccountId,
    /// Owning user.
    pub user_id: UserId,
    /// Display name. Free-form, no validation.
    pub name: String,
    /// Account type (`SPEC §5`).
    pub account_type: AccountType,
    /// Plaid-side stable account identifier; `None` for manually-tracked accounts.
    pub plaid_account_id: Option<String>,
    /// FK to the institution link; `None` for manually-tracked accounts.
    pub plaid_item_id: Option<PlaidItemId>,
    /// Bank or brokerage institution name (e.g. `"Bank of America"`, `"Synchrony"`).
    pub institution_name: Option<String>,
    /// Last 4 digits of the account or card number (e.g. `"4821"`).
    pub account_mask: Option<String>,
}

impl Account {
    /// Human-readable label combining institution and last-4 mask when present.
    #[must_use]
    pub fn display_label(&self) -> String {
        format_institution_mask_label(
            self.institution_name.as_deref(),
            self.account_mask.as_deref(),
        )
        .unwrap_or_else(|| self.name.clone())
    }
}

/// Format an optional `(institution_name, account_mask)` pair into a concise
/// display label (e.g. `"Bank of America ••••4821"`, `"Synchrony"`, `"••••4821"`).
#[must_use]
pub fn format_institution_mask_label(
    institution: Option<&str>,
    mask: Option<&str>,
) -> Option<String> {
    let inst = institution.map(str::trim).filter(|s| !s.is_empty());
    let m = mask.map(str::trim).filter(|s| !s.is_empty());
    match (inst, m) {
        (Some(i), Some(d)) => Some(format!("{i} ••••{d}")),
        (Some(i), None) => Some(i.to_owned()),
        (None, Some(d)) => Some(format!("Account ••••{d}")),
        (None, None) => None,
    }
}

/// Detect `(institution_name, account_mask_last4)` from an uploaded CSV
/// filename and/or its leading header lines.
///
/// Shared between server CSV import and WASM portfolio upload so bank and
/// brokerage statements follow one consistent rule. Calendar years (`2020..=2035`)
/// in filenames (e.g. `stmt_2026_12.csv`) are intentionally ignored so they are
/// never mistaken for account last-4 digits.
#[must_use]
pub fn detect_institution_and_mask(
    filename: &str,
    content: &str,
) -> (Option<String>, Option<String>) {
    let filename_lower = filename.to_ascii_lowercase();
    // Only the preamble above the column-header row describes the account;
    // transaction rows below it name other banks and merchants ("STARRY.COM
    // PURCHASE", "CHASE CREDIT CRD AUTOPAY") and must never pick the institution
    // or the mask.
    let header_sample: String = preamble_lines(content).join("\n");
    let header_lower = header_sample.to_ascii_lowercase();

    let known_institutions: &[(&[&str], &str)] = &[
        (
            &["bank of america", "bankofamerica", "bofa", "boa_", "boa-"],
            "Bank of America",
        ),
        (&["synchrony", "syf"], "Synchrony"),
        (&["morgan stanley", "morganstanley"], "Morgan Stanley"),
        (&["fidelity"], "Fidelity"),
        (&["schwab", "charles schwab"], "Charles Schwab"),
        (&["vanguard"], "Vanguard"),
        (&["chase", "jpmorgan"], "Chase"),
        (&["american express", "amex"], "American Express"),
        (&["capital one", "capitalone"], "Capital One"),
        (&["citibank", "citi_", "citi-"], "Citi"),
        (&["discover"], "Discover"),
        (&["wells fargo", "wellsfargo"], "Wells Fargo"),
        (&["robinhood"], "Robinhood"),
    ];

    // Check filename FIRST so holding names inside the CSV (e.g. "VANGUARD S&P
    // 500 ETF" inside a Charles Schwab CSV) never override the brokerage name.
    let institution = known_institutions
        .iter()
        .find_map(|(patterns, canonical)| {
            patterns
                .iter()
                .any(|p| contains_term(&filename_lower, p))
                .then(|| (*canonical).to_owned())
        })
        .or_else(|| {
            known_institutions.iter().find_map(|(patterns, canonical)| {
                patterns
                    .iter()
                    .any(|p| contains_term(&header_lower, p))
                    .then(|| (*canonical).to_owned())
            })
        });

    // Prefer an explicit last-4 in the header/body (e.g. "XXXX4821", "****4821",
    // "Account Number: 1234564821", "Ending in 4821"), then fall back to the filename.
    let mask =
        extract_mask_from_header(&header_sample).or_else(|| extract_mask_from_filename(filename));
    (institution, mask)
}

/// Cells that mark a CSV's column-header row (compared whole, lowercase).
const COLUMN_HEADER_MARKERS: &[&str] = &[
    "date",
    "transaction date",
    "trans. date",
    "posting date",
    "posted date",
    "post date",
    "trade date",
    "run date",
    "symbol",
    "symbol/cusip",
];

/// The lines of `content` above its column-header row (at most the first 25
/// lines are considered). Without a recognizable header row, the first 25 lines.
fn preamble_lines(content: &str) -> Vec<&str> {
    let head: Vec<&str> = content.lines().take(25).collect();
    let header_row = head.iter().position(|line| {
        line.split(',').any(|cell| {
            let cell = cell.trim().trim_matches('"').trim().to_ascii_lowercase();
            COLUMN_HEADER_MARKERS.contains(&cell.as_str())
        })
    });
    match header_row {
        Some(i) => head[..i].to_vec(),
        None => head,
    }
}

/// Whether lowercase `hay` contains `term` as a word of its own: a letter may
/// not touch either end of the match where the term itself starts or ends with
/// a letter. Digits and punctuation may (`chase_4821`, `chase4821`), so
/// "purchase" never reads as "chase".
fn contains_term(hay: &str, term: &str) -> bool {
    let starts_alpha = term.starts_with(|c: char| c.is_ascii_alphabetic());
    let ends_alpha = term.ends_with(|c: char| c.is_ascii_alphabetic());
    hay.match_indices(term).any(|(i, _)| {
        let before_ok = !starts_alpha
            || !hay[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphabetic());
        let after_ok = !ends_alpha
            || !hay[i + term.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic());
        before_ok && after_ok
    })
}

fn is_likely_calendar_year(four_digits: &str) -> bool {
    four_digits
        .parse::<u32>()
        .is_ok_and(|n| (2020..=2035).contains(&n))
}

fn extract_mask_from_header(header: &str) -> Option<String> {
    for line in header.lines() {
        let lower = line.to_ascii_lowercase();
        let has_acct_cue = lower.contains("account")
            || lower.contains("card")
            || lower.contains("ending in")
            || lower.contains("xxxx")
            || lower.contains("****");
        if !has_acct_cue {
            continue;
        }
        // Scan digit runs of length >= 3 on lines with an explicit account cue:
        // preserve 3-, 4-, or 5-digit masks (ignoring calendar years 2020..=2035),
        // and take the trailing 4 digits for longer raw account numbers (>= 6 digits).
        let mut run = String::new();
        let mut last_candidate: Option<String> = None;
        for ch in line.chars().chain(std::iter::once(' ')) {
            if ch.is_ascii_digit() {
                run.push(ch);
            } else {
                if (3..=5).contains(&run.len()) {
                    if run.len() != 4 || !is_likely_calendar_year(&run) {
                        last_candidate = Some(run.clone());
                    }
                } else if run.len() >= 6 {
                    let tail = run[run.len() - 4..].to_owned();
                    if !is_likely_calendar_year(&tail) {
                        last_candidate = Some(tail);
                    }
                }
                run.clear();
            }
        }
        if last_candidate.is_some() {
            return last_candidate;
        }
    }
    None
}

fn extract_mask_from_filename(filename: &str) -> Option<String> {
    // Strip extension so ".csv" doesn't interfere; scan rightmost non-year 4-digit token.
    let stem = filename
        .rsplit('/')
        .next()
        .unwrap_or(filename)
        .rsplit('\\')
        .next()
        .unwrap_or(filename)
        .split('.')
        .next()
        .unwrap_or(filename);

    let mut run = String::new();
    let mut candidate: Option<String> = None;
    for ch in stem.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() {
            run.push(ch);
        } else {
            if (3..=5).contains(&run.len()) {
                if run.len() != 4 || !is_likely_calendar_year(&run) {
                    candidate = Some(run.clone());
                }
            } else if run.len() >= 6 {
                let tail = run[run.len() - 4..].to_owned();
                if !is_likely_calendar_year(&tail) {
                    candidate = Some(tail);
                }
            }
            run.clear();
        }
    }
    candidate
}

/// Whether two account masks name the same account: equal, or one ends with the
/// other and the shorter has at least 3 digits. Brokerage CSVs show 3 to 5
/// digits ("166", "85966") while Plaid reports the last 4 ("0166", "5966").
///
/// The one rule for comparing masks: the Plaid sync's account matching and the
/// label-to-account resolution ([`crate::account_snapshot::account_for_label`])
/// both call it.
#[must_use]
pub fn masks_match(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    short == long || (short.len() >= 3 && long.ends_with(short))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression (2026-12-08): Bank of America's default checking export
    /// (`stmt.csv`) was saved as "Chase" because a transaction row read
    /// "STARRY.COM 11/11 PURCHASE", and its ending balance became a "Chase" cash
    /// balance on `/portfolio`.
    #[test]
    fn transaction_rows_never_pick_the_institution_or_the_mask() {
        let bofa_stmt = "Description,,Summary Amt.\n\
            Beginning balance as of 11/06/2026,,\"5,968.93\"\n\
            Ending balance as of 12/09/2026,,\"4,122.37\"\n\
            \n\
            Date,Description,Amount,Running Bal.\n\
            11/12/2026,\"STARRY.COM 11/11 PURCHASE STARRY.COM MA\",\"-30.00\",\"5,801.49\"\n\
            11/20/2026,\"CHASE CREDIT CRD DES:AUTOPAY ID:XXXXX48211 INDN:Z\",\"-90.00\",\n";
        assert_eq!(
            detect_institution_and_mask("stmt (5).csv", bofa_stmt),
            (None, None),
            "an unnamed file is left unnamed rather than guessed from its rows"
        );
        // Named in the filename, it still works.
        assert_eq!(
            detect_institution_and_mask("BoA_9428.csv", bofa_stmt),
            (Some("Bank of America".to_owned()), Some("9428".to_owned()))
        );
    }

    #[test]
    fn a_bank_name_must_stand_as_its_own_word() {
        assert!(!contains_term("starry.com 11/11 purchase", "chase"));
        assert!(contains_term("chase_4821.csv", "chase"));
        assert!(contains_term("chase4821.csv", "chase"));
        assert!(contains_term("my chase card", "chase"));
        assert!(contains_term("boa_4821.csv", "boa_"));
        assert!(!contains_term("discovery fund", "discover"));
        assert_eq!(
            detect_institution_and_mask("Purchases_4821.csv", "Date,Amount\n").0,
            None
        );
    }

    #[test]
    fn detect_institution_and_mask_parses_filename_and_ignores_year() {
        let (inst, mask) =
            detect_institution_and_mask("BoA_2026_12_stmt_4821.csv", "Date,Amount\n");
        assert_eq!(inst.as_deref(), Some("Bank of America"));
        assert_eq!(mask.as_deref(), Some("4821"));

        let (inst2, mask2) = detect_institution_and_mask(
            "Synchrony_9012.csv",
            "Transaction Date,Merchant Name,Amount\n",
        );
        assert_eq!(inst2.as_deref(), Some("Synchrony"));
        assert_eq!(mask2.as_deref(), Some("9012"));

        let (inst3, mask3) = detect_institution_and_mask(
            "export.csv",
            "Morgan Stanley Online\nAccount Number: XXXX7744\nSymbol,Quantity\n",
        );
        assert_eq!(inst3.as_deref(), Some("Morgan Stanley"));
        assert_eq!(mask3.as_deref(), Some("7744"));

        // Year alone in filename must NOT be mistaken for an account mask.
        let (_, no_mask) = detect_institution_and_mask("stmt_2026_12.csv", "Date,Amount\n");
        assert_eq!(no_mask, None);

        // 3-digit account masks work in both filenames and CSV headers.
        let (inst4, mask4) = detect_institution_and_mask("MorganStanley_821.csv", "Symbol,Qty\n");
        assert_eq!(inst4.as_deref(), Some("Morgan Stanley"));
        assert_eq!(mask4.as_deref(), Some("821"));

        let (_, mask5) =
            detect_institution_and_mask("export.csv", "Account Ending in 305\nDate,Amount\n");
        assert_eq!(mask5.as_deref(), Some("305"));

        // 5-digit account masks work in both filenames and CSV headers.
        let (inst6, mask6) = detect_institution_and_mask("Fidelity_401k_12345.csv", "Symbol,Qty\n");
        assert_eq!(inst6.as_deref(), Some("Fidelity"));
        assert_eq!(mask6.as_deref(), Some("12345"));

        let (_, mask7) =
            detect_institution_and_mask("export.csv", "Account Number: 54321\nSymbol,Qty\n");
        assert_eq!(mask7.as_deref(), Some("54321"));

        // Multi-bank brokerage filenames (Fidelity 5-digit, Schwab 3-digit, Morgan Stanley 4-digit).
        let (f_inst, f_mask) = detect_institution_and_mask(
            "Portfolio_Positions_Dec-07-2026 Fidelity Account 85966.csv",
            "",
        );
        assert_eq!(f_inst.as_deref(), Some("Fidelity"));
        assert_eq!(f_mask.as_deref(), Some("85966"));

        let (s1_inst, s1_mask) = detect_institution_and_mask(
            "Roth Contributory IRA-Positions-2026-12-07 Charles Schwab Account 771.csv",
            "Symbol,Description\nVOO,VANGUARD S&P 500 ETF\n",
        );
        assert_eq!(s1_inst.as_deref(), Some("Charles Schwab"));
        assert_eq!(s1_mask.as_deref(), Some("771"));

        let (s2_inst, s2_mask) = detect_institution_and_mask(
            "Rollover IRA-Positions-2026-12-07 Charles Schwab Account- 166.csv",
            "",
        );
        assert_eq!(s2_inst.as_deref(), Some("Charles Schwab"));
        assert_eq!(s2_mask.as_deref(), Some("166"));

        let (m_inst, m_mask) =
            detect_institution_and_mask("Holdings Ungrouped - Morgan Stanley 3329.csv", "");
        assert_eq!(m_inst.as_deref(), Some("Morgan Stanley"));
        assert_eq!(m_mask.as_deref(), Some("3329"));
    }
}
