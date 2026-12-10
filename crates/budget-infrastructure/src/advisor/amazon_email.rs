//! Reading a forwarded Amazon email (`docs/AMAZON_EMAIL_INGEST.md`).
//!
//! Gemini says what the email is and quotes its order number and amount; then
//! [`verify`] checks every field against the email itself. An order number
//! must appear in the email, in Amazon's `123-1234567-1234567` shape; an amount
//! must appear exactly as written (`amount_appears_in`). Anything that fails a
//! check becomes [`AmazonEmail::Unreadable`] with the reason, so no figure the
//! email does not show can reach the ledger. The date is never read by the AI:
//! the caller passes the email's own date.
//!
//! Gmail's forwarding confirmation is recognised without AI
//! ([`forwarding_confirmation`]).

use chrono::NaiveDate;
use serde::Deserialize;

use budget_domain::auth::SecretVault;
use budget_domain::inbound_email::{AmazonEmail, amount_appears_in};
use budget_domain::money::Money;
use budget_domain::portfolio::AdvisorError;

/// The most body text sent to the model.
const MAX_BODY_CHARS: usize = 12_000;

/// What the parser is given.
#[derive(Debug, Clone, Copy)]
pub struct EmailToRead<'a> {
    /// The `Subject` header.
    pub subject: &'a str,
    /// The bare `From` address.
    pub from_address: &'a str,
    /// The body as text.
    pub text: &'a str,
    /// The email's date (from its `Date` header, in the home time zone).
    pub date: NaiveDate,
}

/// Gmail's sender for "confirm this forwarding address" emails.
const GMAIL_FORWARDING_SENDER: &str = "forwarding-noreply@google.com";

/// Gmail's one-time forwarding confirmation, if `email` is one: with its
/// confirmation code and confirmation link when the email shows them.
#[must_use]
pub fn forwarding_confirmation(email: &EmailToRead<'_>) -> Option<AmazonEmail> {
    if email.from_address != GMAIL_FORWARDING_SENDER {
        return None;
    }
    // Gmail writes "Confirmation code: 123456789"; take the digits after the
    // last "code" label, and nothing else.
    let lower = email.text.to_ascii_lowercase();
    let code = lower.rfind("confirmation code").and_then(|at| {
        let digits: String = email.text[at..]
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(char::is_ascii_digit)
            .collect();
        (digits.len() >= 6).then_some(digits)
    });
    let link = budget_domain::inbound_email::google_mail_link_in(email.text).map(str::to_owned);
    Some(AmazonEmail::ForwardingConfirmation { code, link })
}

/// The model's answer, before verification.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct WireAmazonEmail {
    /// `order`, `shipment`, `cancellation`, `refund` or `other`.
    #[serde(default)]
    pub kind: String,
    /// The order number exactly as written, or null.
    #[serde(default)]
    pub order_number: Option<String>,
    /// The amount exactly as written (`"48.20"`), or null.
    #[serde(default)]
    pub amount: Option<String>,
    /// What is missing or unclear, in one sentence.
    #[serde(default)]
    pub note: Option<String>,
}

fn system_prompt() -> &'static str {
    "You read one email that the owner's mail account forwarded from Amazon. \
Answer in JSON with these fields:\n\
- kind: \"order\" for an order confirmation (subject like \"Ordered ...\" or \"Your \
Amazon.com order\"), \"shipment\" when items shipped, are out for delivery or were \
delivered, \"cancellation\" when an order or item was cancelled, \"refund\" when money \
was refunded, otherwise \"other\".\n\
- order_number: the Amazon order number exactly as written in the email (for example \
112-1234567-1234567), or null if the email does not show one.\n\
- amount: for an order, the Grand Total (Order Total); for a cancellation, the amount \
cancelled; for a refund, the total refunded (Total refund, after any return shipping \
fee), not the refund subtotal. Copy the digits exactly as \
written, without the $ sign (for example \"48.20\"). Null if the email does not show it. \
For a shipment, null.\n\
- note: one short sentence saying what is missing or unclear, or null.\n\
Never compute, add up or estimate an amount: copy one that is written, or use null."
}

fn user_prompt(email: &EmailToRead<'_>) -> String {
    let body: String = email.text.chars().take(MAX_BODY_CHARS).collect();
    format!(
        "From: {from}\nSubject: {subject}\n\n{body}",
        from = email.from_address,
        subject = email.subject,
    )
}

/// Read `email` with Gemini, then [`verify`] the answer against it.
///
/// # Errors
/// [`AdvisorError`] when no model could be reached or its answer was not
/// JSON. The caller retries later rather than losing the email.
pub async fn read_with_gemini(
    vault: &dyn SecretVault,
    models: &[String],
    email: &EmailToRead<'_>,
) -> Result<AmazonEmail, AdvisorError> {
    if let Some(confirmation) = forwarding_confirmation(email) {
        return Ok(confirmation);
    }
    let (_model, text) = super::generate_gemini_json(
        vault,
        models,
        "amazon-email",
        system_prompt(),
        &user_prompt(email),
    )
    .await?;
    let wire: WireAmazonEmail = serde_json::from_str(&text)
        .map_err(|e| AdvisorError::Parse(format!("amazon email json: {e}")))?;
    Ok(verify(&wire, email))
}

/// Read `email` without AI (`AI_MODE=mock`): the subject decides the kind and
/// the first `Order Total` / `Grand Total` / `Refund Total` figure is the
/// amount. Same [`verify`] checks as the real path.
#[must_use]
pub fn read_offline(email: &EmailToRead<'_>) -> AmazonEmail {
    if let Some(confirmation) = forwarding_confirmation(email) {
        return confirmation;
    }
    let subject = email.subject.to_ascii_lowercase();
    let kind = if subject.contains("refund") {
        "refund"
    } else if subject.contains("cancel") {
        "cancellation"
    } else if [
        "shipped",
        "on the way",
        "out for delivery",
        "delivered",
        "arriving",
    ]
    .iter()
    .any(|w| subject.contains(w))
    {
        "shipment"
    } else if subject.contains("order") {
        "order"
    } else {
        "other"
    };
    let all = format!("{}\n{}", email.subject, email.text);
    let wire = WireAmazonEmail {
        kind: kind.to_owned(),
        order_number: find_order_number(&all),
        amount: [
            "grand total",
            "order total",
            "total refund",
            "refund total",
            "total",
        ]
        .iter()
        .find_map(|label| amount_after(&all, label)),
        note: None,
    };
    verify(&wire, email)
}

/// Check the model's answer against the email; anything unproven becomes
/// [`AmazonEmail::Unreadable`].
#[must_use]
pub fn verify(wire: &WireAmazonEmail, email: &EmailToRead<'_>) -> AmazonEmail {
    let all = format!("{}\n{}", email.subject, email.text);
    let unreadable = |why: &str| AmazonEmail::Unreadable {
        reason: match wire.note.as_deref().filter(|n| !n.trim().is_empty()) {
            Some(note) => format!("{why} ({})", note.trim()),
            None => why.to_owned(),
        },
    };

    // Shipment and delivery emails are recorded only (they mix orders), so a
    // doubtful field there is dropped rather than sent to review.
    if wire.kind.trim() == "shipment" {
        return AmazonEmail::Shipment {
            order_number: wire
                .order_number
                .as_deref()
                .map(str::trim)
                .filter(|n| is_order_number(n) && all.contains(n))
                .map(str::to_owned),
            date: email.date,
        };
    }

    let order_number = match wire.order_number.as_deref().map(str::trim) {
        Some(n) if !n.is_empty() => {
            if !is_order_number(n) || !all.contains(n) {
                return unreadable(&format!(
                    "The order number \"{n}\" read from \"{}\" is not one the email shows.",
                    email.subject
                ));
            }
            Some(n.to_owned())
        }
        _ => None,
    };
    let amount = match wire.amount.as_deref().map(str::trim) {
        Some(a) if !a.is_empty() => {
            let digits: String = a
                .trim_start_matches('$')
                .chars()
                .filter(|c| *c != ',')
                .collect();
            let Ok(money) = Money::try_parse("amount", &digits) else {
                return unreadable(&format!(
                    "\"{}\": the amount \"{a}\" is not a dollar figure.",
                    email.subject
                ));
            };
            if !amount_appears_in(money, &all) {
                return unreadable(&format!(
                    "\"{}\": the amount ${a} is not written in the email.",
                    email.subject
                ));
            }
            Some(money.abs())
        }
        _ => None,
    };

    match wire.kind.trim() {
        "order" => match (order_number, amount) {
            (Some(order_number), Some(total)) => AmazonEmail::Order {
                order_number,
                date: email.date,
                total,
            },
            (None, _) => unreadable(&format!(
                "\"{}\" looks like an order, but it shows no order number.",
                email.subject
            )),
            (Some(n), None) => unreadable(&format!(
                "Order {n} (\"{}\") shows no order total, so nothing was added.",
                email.subject
            )),
        },
        "cancellation" => AmazonEmail::Cancellation {
            order_number,
            date: email.date,
            amount,
        },
        "refund" => AmazonEmail::Refund {
            order_number,
            date: email.date,
            amount,
            to_amazon_balance: refunded_to_amazon_balance(&all),
        },
        _ => unreadable(&format!(
            "\"{}\" is not an order, shipment, cancellation or refund email.",
            email.subject
        )),
    }
}

/// Whether the email says the refund went to the Amazon account (gift card)
/// balance. Read from the email's own words, never from the AI.
fn refunded_to_amazon_balance(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["amazon account balance", "gift card balance"]
        .iter()
        .any(|phrase| lower.contains(phrase))
}

/// Amazon's order-number shape: three letters or digits, then 7 and 7 digits
/// (`112-1234567-1234567`, `D01-1234567-1234567`).
fn is_order_number(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 3
        && parts[0].len() == 3
        && parts[0].chars().all(|c| c.is_ascii_alphanumeric())
        && parts[1].len() == 7
        && parts[1].chars().all(|c| c.is_ascii_digit())
        && parts[2].len() == 7
        && parts[2].chars().all(|c| c.is_ascii_digit())
}

/// The first order number written in `text`.
fn find_order_number(text: &str) -> Option<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .find(|w| is_order_number(w))
        .map(str::to_owned)
}

/// The first `$` figure after `label` (case-insensitive, at the start of a
/// word, so "total" never matches inside "subtotal"), digits only.
fn amount_after(text: &str, label: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let at = lower.match_indices(label).map(|(i, _)| i).find(|&i| {
        lower[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric())
    })? + label.len();
    let rest = &text[at..];
    let dollar = rest.find('$')?;
    if dollar > 40 {
        return None;
    }
    let figure: String = rest[dollar + 1..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
        .filter(|c| *c != ',')
        .collect();
    let figure = figure.trim_end_matches('.').to_owned();
    (!figure.is_empty()).then_some(figure)
}

#[cfg(test)]
#[path = "amazon_email_tests.rs"]
mod tests;
