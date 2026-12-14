//! Forwarded emails: the Amazon store card's only source of transactions
//! (`docs/AMAZON_EMAIL_INGEST.md`).
//!
//! The store card cannot be linked through Plaid, so the owner's mail account
//! forwards Amazon's emails to a Mailgun address, and Mailgun posts each one to
//! the app. Every email received becomes one [`InboundEmail`] record, whatever
//! happens to it, so a retried delivery is recognised by its `Message-Id` and a
//! replayed request by its Mailgun token.
//!
//! What an email does to the ledger ([`AmazonEmail`]):
//! - an **order** adds a pending charge for the order total: committed money,
//!   uncategorized, waiting in the triage inbox like any bank charge;
//! - a **shipment** settles that charge, because Amazon charges at shipment;
//! - a **cancellation** or **refund** adds an uncategorized inflow to triage;
//! - Gmail's one-time **forwarding confirmation** is shown on `/pending`;
//! - anything the app cannot read changes nothing and waits for review.
//!
//! Amounts are never guessed: a figure the email does not show word for word is
//! a review item, not a row ([`amount_appears_in`]).
//!
//! The email is saved first and read afterwards (m0027): a row starts as
//! [`InboundEmailStatus::Received`] holding the fields the reader needs, a
//! worker claims it ([`InboundEmailStatus::Reading`]), reads it, changes the
//! ledger and finishes it ([`InboundEmailStatus::Done`]). Only finished rows
//! have a `kind` and an `outcome`, and they no longer hold the email text.
//!
//! This module holds the types and the port; the parser and the repository
//! live in `budget-infrastructure` (`DOMAIN-1`).

use chrono::{DateTime, NaiveDate, Utc};

use crate::error::RepositoryError;
use crate::ids::{InboundEmailId, TransactionId, UserId};
use crate::money::Money;

/// Prefix of the duplicate-check key an email-created row stores in
/// `plaid_transaction_id` (`"amazon:<order number>"`). Such a row did not come
/// from Plaid; the key keeps one order from ever becoming two rows.
pub const AMAZON_KEY_PREFIX: &str = "amazon:";

/// The duplicate-check key for an Amazon order's charge.
#[must_use]
pub fn amazon_order_key(order_number: &str) -> String {
    format!("{AMAZON_KEY_PREFIX}{order_number}")
}

/// The duplicate-check key for a manually confirmed order review that had no
/// order number (`"amazon:msg:<Message-Id>"`). One email adds at most one row.
#[must_use]
pub fn amazon_msg_order_key(message_id: &str) -> String {
    format!("{AMAZON_KEY_PREFIX}msg:{message_id}")
}

/// The duplicate-check key for an inflow (cancellation or refund) announced by
/// the email `message_id`. One email adds at most one inflow.
#[must_use]
pub fn amazon_inflow_key(message_id: &str) -> String {
    format!("{AMAZON_KEY_PREFIX}inflow:{message_id}")
}

/// What a forwarded email was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundEmailKind {
    /// An Amazon order confirmation.
    Order,
    /// An Amazon shipment notice.
    Shipment,
    /// An Amazon cancellation notice.
    Cancellation,
    /// An Amazon refund notice.
    Refund,
    /// Gmail's one-time "confirm this forwarding address" email.
    ForwardingConfirmation,
    /// Anything else.
    Other,
}

/// What the app did with a forwarded email.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundEmailOutcome {
    /// It changed the ledger.
    Applied,
    /// Its change was already in the ledger (the same order or shipment again).
    AlreadyApplied,
    /// It needed no change (e.g. a second shipment of an already settled order).
    Ignored,
    /// The owner must look at it: listed on `/pending` until dismissed.
    NeedsReview,
}

/// Where a forwarded email is in being handled (`inbound_emails.status`, m0027).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundEmailStatus {
    /// Saved, waiting for a worker (or for its next retry).
    Received,
    /// A worker holds the claim and is reading it.
    Reading,
    /// Finished: it has a kind and an outcome, and no email text.
    Done,
}

/// One finished forwarded email (a row of `inbound_emails` with
/// `status = 'done'`). The body is never kept once the row is done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundEmail {
    /// Surrogate key (`DOMAIN-2`).
    pub id: InboundEmailId,
    /// The budget's owner.
    pub user_id: UserId,
    /// The email's `Message-Id` header: one record per email.
    pub message_id: String,
    /// Mailgun's single-use token from the signed request.
    pub mailgun_token: String,
    /// When the app received it (UTC, `DOMAIN-7`).
    pub received_at: DateTime<Utc>,
    /// The forwarding address it came from.
    pub sender: String,
    /// The email's subject.
    pub subject: String,
    /// What it was.
    pub kind: InboundEmailKind,
    /// What the app did with it.
    pub outcome: InboundEmailOutcome,
    /// The Amazon order number, when the email shows one.
    pub order_number: Option<String>,
    /// The ledger row it created or settled.
    pub transaction_id: Option<TransactionId>,
    /// Why it needs review, or the Gmail confirmation code.
    pub detail: Option<String>,
    /// When the owner dismissed its review item.
    pub reviewed_at: Option<DateTime<Utc>>,
    /// The email's own date in the home time zone (present since m0027).
    pub email_date: Option<NaiveDate>,
    /// Positive dollar figure the reader saw when an order-like email fell
    /// back to review (m0028); used only to pre-fill the `/pending` box.
    pub suggested_amount: Option<Money>,
}

impl InboundEmail {
    /// Whether this email is waiting on the owner (listed on `/pending`).
    #[must_use]
    pub fn is_open_review(&self) -> bool {
        self.outcome == InboundEmailOutcome::NeedsReview && self.reviewed_at.is_none()
    }

    /// Whether this open review item looks like an Amazon order and should
    /// offer the amount box + Confirm button on `/pending`. Non-order items
    /// (forwarding confirmations, shipments, refunds, cancellations, marketing
    /// or "review your purchase" emails) return `false`.
    #[must_use]
    pub fn is_order_like_review(&self) -> bool {
        if !self.is_open_review() {
            return false;
        }
        match self.kind {
            InboundEmailKind::Order => true,
            InboundEmailKind::Shipment
            | InboundEmailKind::Cancellation
            | InboundEmailKind::Refund
            | InboundEmailKind::ForwardingConfirmation => false,
            InboundEmailKind::Other => {
                if self.order_number.is_some() || self.suggested_amount.is_some() {
                    return true;
                }
                let subject = self.subject.to_ascii_lowercase();
                let detail = self
                    .detail
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                subject.starts_with("ordered")
                    || subject.contains("your amazon.com order")
                    || detail.contains("looks like an order")
                    || detail.contains("no order total")
                    || detail.contains("is not written in the email")
            }
        }
    }
}

/// What a forwarded email says, as read by the parser. Every amount is positive
/// and was checked to appear in the email ([`amount_appears_in`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmazonEmail {
    /// An order was placed: its total is spent (committed and charged at once,
    /// owner's decision 2026-12-09).
    Order {
        /// Amazon's order number, e.g. `112-1234567-1234567`.
        order_number: String,
        /// The order date.
        date: NaiveDate,
        /// The order total, positive.
        total: Money,
    },
    /// Shipped, out for delivery or delivered. Recorded only: these emails mix
    /// items and order numbers across orders, so they never change the ledger.
    Shipment {
        /// The order number the email shows, if any (not reliable).
        order_number: Option<String>,
        /// The email's date.
        date: NaiveDate,
    },
    /// An order (or part of one) was cancelled.
    Cancellation {
        /// The order, when the email shows it.
        order_number: Option<String>,
        /// The email's date.
        date: NaiveDate,
        /// The cancelled amount, when the email shows it.
        amount: Option<Money>,
    },
    /// Money was refunded.
    Refund {
        /// The order, when the email shows it.
        order_number: Option<String>,
        /// The email's date.
        date: NaiveDate,
        /// The refunded amount, when the email shows it.
        amount: Option<Money>,
        /// The email says the refund went to the Amazon account (gift card)
        /// balance instead of the card.
        to_amazon_balance: bool,
    },
    /// Gmail asks to confirm the forwarding address.
    ForwardingConfirmation {
        /// The confirmation code, when the email shows one.
        code: Option<String>,
        /// The confirmation link, when the email shows one on a Google mail
        /// host ([`google_mail_link_in`]). Gmail's newer settings page has no
        /// code box, so this link is the way to confirm.
        link: Option<String>,
    },
    /// Not an email the app acts on, or one it could not read.
    Unreadable {
        /// Why, in words the owner can act on.
        reason: String,
        /// Whether the email looked like an order (so `/pending` shows the
        /// amount box to confirm it).
        order_like: bool,
        /// The verified order number, when the email showed one.
        order_number: Option<String>,
        /// Positive dollar figure the reader proposed, when `order_like` is
        /// true (used only to pre-fill the review box, never auto-applied).
        suggested_amount: Option<Money>,
    },
}

impl AmazonEmail {
    /// Build a plain non-order [`AmazonEmail::Unreadable`].
    #[must_use]
    pub fn unreadable(reason: impl Into<String>) -> Self {
        Self::Unreadable {
            reason: reason.into(),
            order_like: false,
            order_number: None,
            suggested_amount: None,
        }
    }
}

/// Whether `amount` is written in `text` exactly as an email shows money:
/// `$1,234.56` or `$1234.56` (cents always shown). Used to reject any figure a
/// parser did not take from the email itself (the no-fabrication rule).
#[must_use]
pub fn amount_appears_in(amount: Money, text: &str) -> bool {
    let fixed = format!("{:.2}", amount.abs().round_to_cents().as_decimal());
    let Some((whole, cents)) = fixed.split_once('.') else {
        return false;
    };
    let grouped_whole = group_thousands(whole);
    let plain = format!("${whole}.{cents}");
    let grouped = format!("${grouped_whole}.{cents}");
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let has_dollar_decimal = [plain.as_str(), grouped.as_str()].iter().any(|needle| {
        compact.match_indices(needle).any(|(at, _)| {
            // `$12.30` must not match inside `$12.305` (no such price, but
            // keep the match exact): the next char may not be a digit.
            !compact[at + needle.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
        })
    });
    if has_dollar_decimal {
        return true;
    }

    // Split cents: `$12 34` or `$12\n34` (e.g. HTML `$12<sup>34</sup>` after
    // tag stripping). Requires a `$`, whitespace between dollars and cents,
    // and exactly two cent digits not followed by a digit or `.`.
    if has_split_cents(text, whole, &grouped_whole, cents) {
        return true;
    }

    // Plain-text Amazon emails write `Grand Total:\r\n48.20 USD` (or `USD 48.20`)
    // with no `$` sign. Require the explicit `USD` label and exact number boundaries.
    let plain_num = format!("{whole}.{cents}");
    let grouped_num = format!("{grouped_whole}.{cents}");
    has_usd_amount(text, &plain_num) || has_usd_amount(text, &grouped_num)
}

/// Whether `$<whole><ws><cents>` (or grouped whole) appears in `text`, with
/// whitespace separating dollars and cents and no trailing digit or `.`.
fn has_split_cents(text: &str, whole: &str, grouped_whole: &str, cents: &str) -> bool {
    for (dollar_at, _) in text.match_indices('$') {
        let after_dollar = text[dollar_at + 1..].trim_start();
        for w in [whole, grouped_whole] {
            let Some(after_whole) = after_dollar.strip_prefix(w) else {
                continue;
            };
            // Must have at least one whitespace character between dollars and cents
            // so `$1234` never matches `$12.34`.
            let trimmed = after_whole.trim_start();
            if trimmed.len() == after_whole.len() {
                continue;
            }
            if let Some(after_cents) = trimmed.strip_prefix(cents) {
                let next = after_cents.chars().next();
                if !next.is_some_and(|c| c.is_ascii_digit() || c == '.') {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether `<num> USD` or `USD <num>` (case-insensitive `USD`) appears in `text`
/// with clean numeric and word boundaries.
fn has_usd_amount(text: &str, num: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.match_indices(num).any(|(at, _)| {
        let prev = lower[..at].chars().next_back();
        if prev.is_some_and(|c| c.is_ascii_digit() || c == '.' || c == ',') {
            return false;
        }
        let after = &lower[at + num.len()..];
        if after.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return false;
        }
        // Suffix form: `<num> usd`
        if let Some(after_usd) = after.trim_start().strip_prefix("usd")
            && !after_usd
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return true;
        }
        // Prefix form: `usd <num>`
        let before = lower[..at].trim_end();
        if let Some(before_usd) = before.strip_suffix("usd")
            && !before_usd
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return true;
        }
        false
    })
}

/// `"1234567"` → `"1,234,567"`.
fn group_thousands(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Hosts a Gmail forwarding-confirmation link may point at. Any other link
/// is never shown to the owner as one to click.
pub const GOOGLE_MAIL_LINK_PREFIXES: [&str; 3] = [
    "https://mail-settings.google.com/",
    "https://mail.google.com/",
    "https://isolated.mail.google.com/",
];

/// The first link in `text` on a Google mail host
/// ([`GOOGLE_MAIL_LINK_PREFIXES`]), up to the first space or delimiter.
#[must_use]
pub fn google_mail_link_in(text: &str) -> Option<&str> {
    GOOGLE_MAIL_LINK_PREFIXES
        .iter()
        .filter_map(|prefix| text.find(prefix))
        .min()
        .map(|start| {
            let rest = &text[start..];
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | ')'))
                .unwrap_or(rest.len());
            &rest[..end]
        })
}

/// An email just received, saved before anything reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewInboundEmail {
    /// Surrogate key.
    pub id: InboundEmailId,
    /// The budget's owner.
    pub user_id: UserId,
    /// The email's `Message-Id` (or `mailgun-token:<token>` when it has none).
    pub message_id: String,
    /// Mailgun's single-use token.
    pub mailgun_token: String,
    /// When the app received it (UTC): the start of the give-up clock.
    pub received_at: DateTime<Utc>,
    /// The forwarding address (envelope sender).
    pub sender: String,
    /// The email's subject.
    pub subject: String,
    /// The bare `From` address.
    pub from_address: String,
    /// The text the reader sees (at most [`MAX_EMAIL_TEXT_BYTES`]).
    pub email_text: String,
    /// The email's own date in the home time zone, fixed at receipt.
    pub email_date: NaiveDate,
}

/// The most email text kept for the reader (256 KiB); longer text is cut.
pub const MAX_EMAIL_TEXT_BYTES: usize = 256 * 1024;

/// `text` cut to [`MAX_EMAIL_TEXT_BYTES`] at a character boundary, and whether
/// it was cut.
#[must_use]
pub fn cap_email_text(text: &str) -> (&str, bool) {
    if text.len() <= MAX_EMAIL_TEXT_BYTES {
        return (text, false);
    }
    let mut end = MAX_EMAIL_TEXT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

/// How saving a received email ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertReceived {
    /// A new row was saved.
    Inserted,
    /// The same `(user, Message-Id)` is already saved (a re-delivery, or two
    /// deliveries at once).
    DuplicateMessage,
    /// Another email already used this Mailgun token (a replay).
    DuplicateToken,
}

/// A row a worker has claimed: everything the reader and the ledger step need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedEmail {
    /// Surrogate key.
    pub id: InboundEmailId,
    /// The budget's owner.
    pub user_id: UserId,
    /// The email's `Message-Id`.
    pub message_id: String,
    /// When it was first received (the give-up clock).
    pub received_at: DateTime<Utc>,
    /// The email's subject.
    pub subject: String,
    /// The bare `From` address.
    pub from_address: String,
    /// The text to read.
    pub email_text: String,
    /// The email's date.
    pub email_date: NaiveDate,
    /// Claims so far, this one included (1 on the first attempt).
    pub attempts: i32,
}

/// What a worker records when it finishes a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailFinish {
    /// What the email was.
    pub kind: InboundEmailKind,
    /// What the app did.
    pub outcome: InboundEmailOutcome,
    /// The order number, when the email shows one.
    pub order_number: Option<String>,
    /// The ledger row created or already present.
    pub transaction_id: Option<TransactionId>,
    /// Why it needs review, or the Gmail confirmation code.
    pub detail: Option<String>,
    /// Positive dollar figure the reader saw for an order-like review item.
    pub suggested_amount: Option<Money>,
}

/// A row not yet done, as the startup sweep sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedEmail {
    /// Surrogate key.
    pub id: InboundEmailId,
    /// `Received` or `Reading`.
    pub status: InboundEmailStatus,
    /// When a `Received` row is next due (None: now).
    pub next_attempt_at: Option<DateTime<Utc>>,
    /// When a `Reading` row's claim expires.
    pub claimed_until: Option<DateTime<Utc>>,
}

/// An email saved but not read yet, as `/pending` shows it. Holds no email
/// text and no address: only what the one-line notice needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadEmailSummary {
    /// Surrogate key.
    pub id: InboundEmailId,
    /// The email's subject.
    pub subject: String,
    /// `Received` or `Reading`.
    pub status: InboundEmailStatus,
    /// Claims so far (0: never tried).
    pub attempts: i32,
    /// When a `Received` row is next due, after a failed attempt.
    pub next_attempt_at: Option<DateTime<Utc>>,
}

/// Stores [`InboundEmail`] records.
#[async_trait::async_trait]
pub trait InboundEmailRepository: Send + Sync {
    /// Whether any record (in any status) exists for the email `message_id` of
    /// `user_id`.
    async fn message_recorded(
        &self,
        user_id: UserId,
        message_id: &str,
    ) -> Result<bool, RepositoryError>;

    /// Save a received email as `status = 'received'`. A unique violation is
    /// an answer, not an error ([`InsertReceived`]).
    async fn insert_received(
        &self,
        email: &NewInboundEmail,
    ) -> Result<InsertReceived, RepositoryError>;

    /// Claim row `id` in ONE atomic statement: it must be `received`, or
    /// `reading` with a claim that expired before `now`. On success it is
    /// `reading` until `now + lease`, `attempts` is one higher, and the row's
    /// fields are returned. `None`: another worker holds it, or it is done.
    async fn claim(
        &self,
        id: InboundEmailId,
        now: DateTime<Utc>,
        lease: chrono::Duration,
    ) -> Result<Option<ClaimedEmail>, RepositoryError>;

    /// Give a claimed row back as `received`, due again at `next_attempt_at`,
    /// remembering why the attempt failed.
    async fn release_for_retry(
        &self,
        id: InboundEmailId,
        next_attempt_at: DateTime<Utc>,
        last_error: &str,
    ) -> Result<(), RepositoryError>;

    /// Mark row `id` done with `finish`, and clear its email text, in one
    /// statement.
    async fn finish(&self, id: InboundEmailId, finish: &EmailFinish)
    -> Result<(), RepositoryError>;

    /// Every row not done (`received`, or `reading`), oldest first. Run once
    /// at startup; never on a timer.
    async fn list_unfinished(&self) -> Result<Vec<UnfinishedEmail>, RepositoryError>;

    /// The user's emails saved but not done, oldest first, as the light
    /// summary `/pending` shows: never the email text or address. Run when the
    /// page loads, never on a timer.
    async fn list_unread(
        &self,
        user_id: UserId,
    ) -> Result<Vec<UnreadEmailSummary>, RepositoryError>;

    /// Whether a request carrying this Mailgun token was already accepted.
    async fn token_used(&self, mailgun_token: &str) -> Result<bool, RepositoryError>;

    /// Mark the finished record `id` of `user_id` as seen by the owner (it
    /// leaves `/pending`). Does nothing when it is already marked or unknown.
    async fn mark_reviewed(
        &self,
        user_id: UserId,
        id: InboundEmailId,
        at: DateTime<Utc>,
    ) -> Result<(), RepositoryError>;

    /// Mark an open review record `id` of `user_id` as confirmed: sets
    /// `outcome` (`Applied` or `AlreadyApplied`), `transaction_id`, and
    /// `reviewed_at` in one statement. Returns `true` when the open review row
    /// was updated, `false` when it was already reviewed or not found.
    async fn resolve_review(
        &self,
        user_id: UserId,
        id: InboundEmailId,
        outcome: InboundEmailOutcome,
        transaction_id: TransactionId,
        at: DateTime<Utc>,
    ) -> Result<bool, RepositoryError>;

    /// The user's records waiting on review, oldest first.
    async fn list_open_reviews(
        &self,
        user_id: UserId,
    ) -> Result<Vec<InboundEmail>, RepositoryError>;

    /// The record `id` of `user_id`, if it exists.
    async fn find(
        &self,
        user_id: UserId,
        id: InboundEmailId,
    ) -> Result<Option<InboundEmail>, RepositoryError>;
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn only_google_mail_links_are_taken_whole() {
        let text = "Phish: https://evil.test/x then\n<a href=\"https://mail-settings.google.com/mail/vf-%5BA%5D-b1\">confirm</a>";
        assert_eq!(
            google_mail_link_in(text),
            Some("https://mail-settings.google.com/mail/vf-%5BA%5D-b1")
        );
        assert_eq!(
            google_mail_link_in("see https://isolated.mail.google.com/mail/vf-z) ok"),
            Some("https://isolated.mail.google.com/mail/vf-z")
        );
        assert_eq!(
            google_mail_link_in("https://mail.google.com.evil.test/x"),
            None
        );
        assert_eq!(google_mail_link_in("no links here"), None);
    }

    #[test]
    fn an_amount_must_appear_as_written() {
        let text = "Order Total: $1,048.20\nItems: $1048.20";
        assert!(amount_appears_in(Money::from_minor(104_820), text));
        assert!(amount_appears_in(Money::from_minor(-104_820), text));
        assert!(amount_appears_in(
            Money::from_minor(4_820),
            "Grand Total:  $48.20 "
        ));
        assert!(!amount_appears_in(Money::from_minor(4_800), "Total $48.20"));
        assert!(!amount_appears_in(Money::from_minor(4_820), "Total 48.20"));
        assert!(!amount_appears_in(Money::from_minor(482), "Total $4.825"));
        assert!(amount_appears_in(Money::from_minor(5), "Tax $0.05"));
    }

    #[test]
    fn usd_labeled_amounts_are_accepted_with_exact_boundaries() {
        assert!(amount_appears_in(
            Money::from_minor(4_820),
            "Grand Total:\r\n48.20 USD"
        ));
        assert!(amount_appears_in(
            Money::from_minor(4_820),
            "Grand Total: USD 48.20"
        ));
        assert!(amount_appears_in(
            Money::from_minor(104_820),
            "Grand Total:\n1,048.20 usd"
        ));
        // Boundary guards: must not match a suffix of a larger number or prefix of more digits.
        assert!(!amount_appears_in(
            Money::from_minor(4_820),
            "Grand Total: 148.20 USD"
        ));
        assert!(!amount_appears_in(
            Money::from_minor(4_820),
            "Grand Total: 48.205 USD"
        ));
        assert!(!amount_appears_in(
            Money::from_minor(4_800),
            "Grand Total:\r\n48.20 USD"
        ));
    }

    #[test]
    fn split_cents_with_dollar_sign_are_accepted_only_when_adjacent() {
        assert!(amount_appears_in(
            Money::from_minor(1_234),
            "Order Total: $12 34"
        ));
        assert!(amount_appears_in(
            Money::from_minor(1_234),
            "Order Total:\n$12\n34"
        ));
        assert!(amount_appears_in(
            Money::from_minor(104_820),
            "Order Total: $1,048 20"
        ));
        // Reject more than 2 cent digits, missing currency marker, or different amount.
        assert!(!amount_appears_in(
            Money::from_minor(1_234),
            "Order Total: $12 345"
        ));
        assert!(!amount_appears_in(
            Money::from_minor(1_234),
            "Order Total: 12 34"
        ));
        assert!(!amount_appears_in(
            Money::from_minor(1_235),
            "Order Total: $12 34"
        ));
    }

    #[test]
    fn email_text_is_cut_to_the_cap_at_a_character_boundary() {
        let short = "Order Total: $20.00";
        assert_eq!(cap_email_text(short), (short, false));
        let exact = "a".repeat(MAX_EMAIL_TEXT_BYTES);
        assert_eq!(cap_email_text(&exact).0.len(), MAX_EMAIL_TEXT_BYTES);
        assert!(!cap_email_text(&exact).1);
        // A 3-byte character straddling the cap is dropped whole, not split.
        let straddling = format!("{}€", "a".repeat(MAX_EMAIL_TEXT_BYTES - 1));
        let (kept, cut) = cap_email_text(&straddling);
        assert!(cut);
        assert_eq!(kept.len(), MAX_EMAIL_TEXT_BYTES - 1);
    }

    #[test]
    fn keys_carry_the_amazon_prefix() {
        assert_eq!(amazon_order_key("112-1"), "amazon:112-1");
        assert_eq!(amazon_inflow_key("<a@b>"), "amazon:inflow:<a@b>");
    }

    #[test]
    fn only_undismissed_review_rows_are_open() {
        let now = DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap();
        let mut e = InboundEmail {
            id: InboundEmailId::new(uuid::Uuid::new_v4()),
            user_id: UserId::new(uuid::Uuid::new_v4()),
            message_id: "<m@x>".into(),
            mailgun_token: "t".into(),
            received_at: now,
            sender: "a@b".into(),
            subject: "s".into(),
            kind: InboundEmailKind::Other,
            outcome: InboundEmailOutcome::NeedsReview,
            order_number: None,
            transaction_id: None,
            detail: Some("unreadable".into()),
            reviewed_at: None,
            email_date: None,
            suggested_amount: None,
        };
        assert!(e.is_open_review());
        e.reviewed_at = Some(now);
        assert!(!e.is_open_review());
        e.reviewed_at = None;
        e.outcome = InboundEmailOutcome::Applied;
        assert!(!e.is_open_review());
    }
}
