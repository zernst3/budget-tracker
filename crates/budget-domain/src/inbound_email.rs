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

/// One forwarded email received (a row of `inbound_emails`). The body is never
/// stored.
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
}

impl InboundEmail {
    /// Whether this email is waiting on the owner (listed on `/pending`).
    #[must_use]
    pub fn is_open_review(&self) -> bool {
        self.outcome == InboundEmailOutcome::NeedsReview && self.reviewed_at.is_none()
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
    },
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
    let plain = format!("${whole}.{cents}");
    let grouped = format!("${}.{cents}", group_thousands(whole));
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    [plain, grouped].iter().any(|needle| {
        compact.match_indices(needle.as_str()).any(|(at, _)| {
            // `$12.30` must not match inside `$12.305` (no such price, but
            // keep the match exact): the next char may not be a digit.
            !compact[at + needle.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
        })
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

/// Stores [`InboundEmail`] records.
#[async_trait::async_trait]
pub trait InboundEmailRepository: Send + Sync {
    /// The record for the email `message_id` of `user_id`, if one exists.
    async fn find_by_message_id(
        &self,
        user_id: UserId,
        message_id: &str,
    ) -> Result<Option<InboundEmail>, RepositoryError>;

    /// Whether a request carrying this Mailgun token was already accepted.
    async fn token_used(&self, mailgun_token: &str) -> Result<bool, RepositoryError>;

    /// Insert or update a record.
    async fn save(&self, email: &InboundEmail) -> Result<(), RepositoryError>;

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
        };
        assert!(e.is_open_review());
        e.reviewed_at = Some(now);
        assert!(!e.is_open_review());
        e.reviewed_at = None;
        e.outcome = InboundEmailOutcome::Applied;
        assert!(!e.is_open_review());
    }
}
