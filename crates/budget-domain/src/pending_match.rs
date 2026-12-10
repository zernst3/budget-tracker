//! Deterministic closed -> open pending-charge matcher (`BUDGET-NO-DOUBLE-CHARGE-1`).
//!
//! Pure (no I/O), so it lives in the domain: `/pending` triage uses it to suggest
//! which open charge a closed CSV row settles (CSV / Local mode), and the Plaid
//! sync engine uses it to hand charges entered before the switch to Plaid over to
//! their Plaid transactions (`docs/PLAID_SYNC_DESIGN.md` §2.10).
//!
//! When a closed (`Settled`) row arrives from a bank/card CSV, the same purchase
//! often already sits in the ledger as an open charge: a `Pending` row added via
//! Paste Pending / the Budget Assistant, or an unmatched `Expected` placeholder.
//! Triaging the closed row without settling that open charge would count the money
//! twice. This module proposes, for every closed inbox row, the open charge it most
//! plausibly settles, so the UI can pre-select it for the user to confirm.
//!
//! Nothing here mutates data. In triage the result is a suggestion the user
//! confirms (`budget_app_services::triage::TriageService::triage` does the settle);
//! the Plaid engine applies its own matches inside the sync's unit of work.
//!
//! ## Scoring (pure, no I/O)
//!
//! A candidate must have the same sign as the closed row and a date within
//! [`MAX_DAYS_PENDING_BEFORE`] days before / [`MAX_DAYS_PENDING_AFTER`] days after
//! it. Then:
//!   - **exact amount** (to the cent) scores [`EXACT_AMOUNT_SCORE`]; an amount
//!     within [`NEAR_AMOUNT_PCT`]% (tips, fuel pre-auth holds) is allowed ONLY when
//!     the merchant names also overlap, and scores [`NEAR_AMOUNT_SCORE`];
//!   - **merchant overlap** adds up to [`MERCHANT_MAX_SCORE`] (shared significant
//!     words / prefixes, normalized so `"AMZN Mktp US*2X3"` and `"Amazon order"`
//!     can still meet on amount and date even when the words differ);
//!   - **date proximity** adds up to [`DATE_MAX_SCORE`].
//!
//! Assignment is greedy and one-to-one by descending score (ties broken by ids so
//! the output is deterministic): two closed rows never claim the same open charge.

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use rust_decimal::Decimal;

use crate::ids::TransactionId;
use crate::money::Money;

/// How many days BEFORE the closed row's date an open charge may be dated (bank
/// settlement lag, plus a weekend / holiday cushion).
pub const MAX_DAYS_PENDING_BEFORE: i64 = 14;
/// How many days AFTER the closed row's date an open charge may be dated (an
/// `Expected` placeholder scheduled a little later than the charge actually hit).
pub const MAX_DAYS_PENDING_AFTER: i64 = 5;
/// Score for an exact-to-the-cent amount match.
pub const EXACT_AMOUNT_SCORE: u32 = 60;
/// Score for a near amount match (only allowed with merchant overlap).
pub const NEAR_AMOUNT_SCORE: u32 = 30;
/// Maximum relative difference (percent of the larger magnitude) for a near
/// amount match.
pub const NEAR_AMOUNT_PCT: i64 = 25;
/// Maximum merchant-overlap contribution.
pub const MERCHANT_MAX_SCORE: u32 = 40;
/// Maximum date-proximity contribution.
pub const DATE_MAX_SCORE: u32 = 20;
/// Minimum total score for a suggestion to be offered at all.
pub const MIN_SUGGEST_SCORE: u32 = 65;

/// The minimal view of a transaction the matcher needs (both sides).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchCandidate {
    /// Transaction id.
    pub id: TransactionId,
    /// Transaction date.
    pub date: NaiveDate,
    /// Signed amount (negative = expense).
    pub amount: Money,
    /// Merchant / bank description.
    pub description: String,
    /// The row is already triaged as a transfer (a card payment entered by
    /// hand before it posted). Such a row matches only on the exact amount AND
    /// shared merchant words: a same-amount expense taking it over would inherit
    /// the transfer flag and drop out of the budget.
    pub is_transfer: bool,
}

impl From<&crate::transaction::Transaction> for MatchCandidate {
    fn from(t: &crate::transaction::Transaction) -> Self {
        Self {
            id: t.id,
            date: t.date,
            amount: t.amount,
            description: t.description.clone(),
            is_transfer: t.is_transfer,
        }
    }
}

/// Filler words that appear in bank descriptors but say nothing about the
/// merchant.
const STOPWORDS: &[&str] = &[
    "the",
    "and",
    "pos",
    "purchase",
    "debit",
    "credit",
    "card",
    "pending",
    "www",
    "com",
    "inc",
    "llc",
    "ltd",
    "corp",
    "co",
    "payment",
    "order",
    "online",
    "recurring",
    "checkcard",
    "visa",
    "mastercard",
    "sq",
    "tst",
    "paypal",
    "usa",
    "us",
];

/// Lower-cased significant merchant tokens: alphanumeric runs of length >= 3 that
/// are not pure digits and not filler words.
#[must_use]
pub fn merchant_tokens(description: &str) -> HashSet<String> {
    description
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| tok.len() >= 3)
        .filter(|tok| !tok.chars().all(|c| c.is_ascii_digit()))
        .filter(|tok| !STOPWORDS.contains(tok))
        .map(str::to_owned)
        .collect()
}

/// Two tokens "meet" when equal, or when one is a >= 4-char prefix of the other
/// (`"starbuck"` vs `"starbucks"`, `"shoprite"` vs `"shopritegreater"`).
fn tokens_meet(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    short.len() >= 4 && long.starts_with(short)
}

/// Merchant overlap in `[0, MERCHANT_MAX_SCORE]`: the share of the SMALLER token
/// set that meets a token in the other set.
#[must_use]
pub fn merchant_overlap_score(a: &str, b: &str) -> u32 {
    let ta = merchant_tokens(a);
    let tb = merchant_tokens(b);
    if ta.is_empty() || tb.is_empty() {
        return 0;
    }
    let (small, large) = if ta.len() <= tb.len() {
        (&ta, &tb)
    } else {
        (&tb, &ta)
    };
    let hits = small
        .iter()
        .filter(|s| large.iter().any(|l| tokens_meet(s, l)))
        .count();
    let hits = u32::try_from(hits).unwrap_or(u32::MAX);
    let total = u32::try_from(small.len()).unwrap_or(u32::MAX).max(1);
    (hits.saturating_mul(MERCHANT_MAX_SCORE)) / total
}

/// Score how plausibly `open` is the pending version of `closed`. `None` = not a
/// candidate at all (wrong sign, out of the date window, or amounts too far apart).
#[must_use]
pub fn score_pending_match(closed: &MatchCandidate, open: &MatchCandidate) -> Option<u32> {
    if closed.id == open.id {
        return None;
    }
    if closed.amount.is_zero()
        || open.amount.is_zero()
        || closed.amount.is_negative() != open.amount.is_negative()
    {
        return None;
    }

    // Positive = the open charge is dated BEFORE the closed row (the usual case).
    let days_before = (closed.date - open.date).num_days();
    if days_before > MAX_DAYS_PENDING_BEFORE || -days_before > MAX_DAYS_PENDING_AFTER {
        return None;
    }

    let merchant = merchant_overlap_score(&closed.description, &open.description);

    let closed_abs = closed.amount.abs().round_to_cents();
    let open_abs = open.amount.abs().round_to_cents();
    // A transfer row (or a transfer settling one) is paired only on the exact
    // amount and shared merchant words (see `MatchCandidate::is_transfer`).
    if (open.is_transfer || closed.is_transfer) && (closed_abs != open_abs || merchant == 0) {
        return None;
    }
    let amount_score = if closed_abs == open_abs {
        EXACT_AMOUNT_SCORE
    } else {
        let a = closed_abs.as_decimal();
        let b = open_abs.as_decimal();
        let larger = a.max(b);
        let diff = (a - b).abs();
        // diff / larger <= NEAR_AMOUNT_PCT / 100, compared without division.
        let within = diff * Decimal::from(100) <= larger * Decimal::from(NEAR_AMOUNT_PCT);
        if within && merchant > 0 {
            NEAR_AMOUNT_SCORE
        } else {
            return None;
        }
    };

    let distance = u32::try_from(days_before.unsigned_abs().min(10)).unwrap_or(10);
    let date_score = DATE_MAX_SCORE.saturating_sub(distance * 2);

    Some(amount_score + merchant + date_score)
}

/// Propose a one-to-one closed -> open assignment. Returns a map from each closed
/// row id to the open charge id it most plausibly settles (rows with no candidate
/// scoring at least [`MIN_SUGGEST_SCORE`] are absent).
#[must_use]
pub fn suggest_pending_matches(
    closed_rows: &[MatchCandidate],
    open_charges: &[MatchCandidate],
) -> HashMap<TransactionId, TransactionId> {
    let mut scored: Vec<(u32, &MatchCandidate, &MatchCandidate)> = Vec::new();
    for closed in closed_rows {
        for open in open_charges {
            if let Some(score) = score_pending_match(closed, open)
                && score >= MIN_SUGGEST_SCORE
            {
                scored.push((score, closed, open));
            }
        }
    }
    // Highest score first; deterministic tie-break on ids.
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.id.to_string().cmp(&b.1.id.to_string()))
            .then_with(|| a.2.id.to_string().cmp(&b.2.id.to_string()))
    });

    let mut used_closed: HashSet<TransactionId> = HashSet::new();
    let mut used_open: HashSet<TransactionId> = HashSet::new();
    let mut out = HashMap::new();
    for (_, closed, open) in scored {
        if used_closed.contains(&closed.id) || used_open.contains(&open.id) {
            continue;
        }
        used_closed.insert(closed.id);
        used_open.insert(open.id);
        out.insert(closed.id, open.id);
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn cand(desc: &str, cents: i64, y: i32, m: u32, d: u32) -> MatchCandidate {
        MatchCandidate {
            is_transfer: false,
            id: TransactionId::generate(),
            date: NaiveDate::from_ymd_opt(y, m, d).unwrap(),
            amount: Money::from_minor(cents),
            description: desc.to_owned(),
        }
    }

    fn transfer(desc: &str, cents: i64, y: i32, m: u32, d: u32) -> MatchCandidate {
        MatchCandidate {
            is_transfer: true,
            ..cand(desc, cents, y, m, d)
        }
    }

    #[test]
    fn a_pasted_card_payment_triaged_as_transfer_is_taken_over() {
        // The 2026-12-10 switch: a pasted, transfer-triaged store card payment
        // and Plaid's own copy of it.
        let pasted = transfer("AMZ_STORECRD_PMT PAYMENT ON 12/09", -26_150, 2026, 12, 9);
        let plaid = cand(
            "ACH HOLD AMZ_STORECRD_PMT PAYMENT ON 12/09",
            -26_150,
            2026,
            12,
            9,
        );
        let pairs =
            suggest_pending_matches(std::slice::from_ref(&plaid), std::slice::from_ref(&pasted));
        assert_eq!(pairs.get(&plaid.id), Some(&pasted.id));
    }

    #[test]
    fn a_same_amount_expense_never_takes_over_a_transfer() {
        let pasted = transfer("AMZ_STORECRD_PMT PAYMENT", -26_150, 2026, 12, 9);
        let expense = cand("BLUE BOTTLE COFFEE", -26_150, 2026, 12, 9);
        assert_eq!(score_pending_match(&expense, &pasted), None);
        // Shared words but a different amount: still not a transfer match.
        let near = cand("AMZ_STORECRD_PMT PAYMENT", -26_000, 2026, 12, 9);
        assert_eq!(score_pending_match(&near, &pasted), None);
    }

    #[test]
    fn exact_amount_and_merchant_match_is_suggested() {
        let closed = cand("STARBUCKS STORE 12345 NEW YORK NY", -675, 2026, 12, 4);
        let open = cand("Starbucks", -675, 2026, 12, 2);
        let other = cand("Shell Oil", -4_000, 2026, 12, 2);
        let m = suggest_pending_matches(
            std::slice::from_ref(&closed),
            &[other.clone(), open.clone()],
        );
        assert_eq!(m.get(&closed.id), Some(&open.id));
    }

    #[test]
    fn exact_amount_alone_within_window_is_suggested_even_with_different_words() {
        // Order emails and card descriptors often share no words at all.
        let closed = cand("AMZN Mktp US*2X3YZ", -2_399, 2026, 12, 6);
        let open = cand("Amazon order: USB-C cable", -2_399, 2026, 12, 3);
        let m = suggest_pending_matches(std::slice::from_ref(&closed), std::slice::from_ref(&open));
        assert_eq!(m.get(&closed.id), Some(&open.id));
    }

    #[test]
    fn tip_adjusted_restaurant_charge_matches_only_with_merchant_overlap() {
        let closed = cand("JOES PIZZA BROOKLYN", -3_600, 2026, 12, 5);
        let pending_pre_tip = cand("Joes Pizza", -3_000, 2026, 12, 4);
        let unrelated_same_size = cand("Barnes Noble", -3_000, 2026, 12, 4);

        assert!(score_pending_match(&closed, &pending_pre_tip).is_some());
        assert!(
            score_pending_match(&closed, &unrelated_same_size).is_none(),
            "a 20% different amount with no merchant overlap must never match"
        );
    }

    #[test]
    fn sign_mismatch_and_out_of_window_rows_are_rejected() {
        let closed = cand("Target", -5_000, 2026, 12, 20);
        let refund = cand("Target", 5_000, 2026, 12, 19);
        let too_old = cand("Target", -5_000, 2026, 11, 20);
        let too_late = cand("Target", -5_000, 2026, 12, 31);
        assert!(score_pending_match(&closed, &refund).is_none());
        assert!(score_pending_match(&closed, &too_old).is_none());
        assert!(score_pending_match(&closed, &too_late).is_none());
    }

    #[test]
    fn assignment_is_one_to_one_and_prefers_the_closer_date() {
        // Two identical $5 coffees pending; two settled — each pending is claimed once.
        let p1 = cand("Blue Bottle Coffee", -500, 2026, 12, 1);
        let p2 = cand("Blue Bottle Coffee", -500, 2026, 12, 8);
        let c1 = cand("BLUE BOTTLE COFFEE NY", -500, 2026, 12, 2);
        let c2 = cand("BLUE BOTTLE COFFEE NY", -500, 2026, 12, 9);
        let m = suggest_pending_matches(&[c1.clone(), c2.clone()], &[p1.clone(), p2.clone()]);
        assert_eq!(m.len(), 2);
        assert_eq!(m.get(&c1.id), Some(&p1.id));
        assert_eq!(m.get(&c2.id), Some(&p2.id));
    }

    #[test]
    fn a_row_never_matches_itself() {
        let row = cand("Netflix", -1_599, 2026, 12, 1);
        assert!(score_pending_match(&row, &row).is_none());
    }

    #[test]
    fn merchant_tokens_drop_digits_and_filler_words() {
        let t = merchant_tokens("POS PURCHASE SHOPRITE 0042 #123 www.shoprite.com");
        assert!(t.contains("shoprite"));
        assert!(!t.contains("pos"));
        assert!(!t.contains("0042"));
        assert!(!t.contains("com"));
    }
}
