//! One email as Mailgun's inbound route posts it, and the checks that decide
//! whether the app may act on it (`docs/AMAZON_EMAIL_INGEST.md`).
//!
//! Field names follow Mailgun's "Receiving messages via HTTP" docs (read
//! 2026-12-09): `signature`, `timestamp`, `token`, `recipient`, `sender` (the
//! envelope sender), `from`, `subject`, `body-plain`, `body-html`,
//! `message-headers` (a JSON array of `[name, value]` pairs), and each header
//! again as its own field.
//!
//! The checks, each against a named threat:
//! - [`verify_signature`]: the request came from Mailgun (forged requests);
//! - [`MailgunMessage::is_fresh`]: it is recent (old captured requests);
//! - the token is single-use, checked by the caller against `inbound_emails`
//!   (replayed requests);
//! - [`MailgunMessage::forwarded_by`]: the owner's mail account forwarded it
//!   (strangers writing to the address);
//! - [`MailgunMessage::dmarc_failed`]: the sender's domain did not disown it
//!   (spoofed Amazon mail).

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The longest Mailgun keeps retrying a delivery is 8 hours; a request older
/// than this is refused.
pub const MAX_REQUEST_AGE_HOURS: i64 = 24;

/// Whether `signature` is Mailgun's HMAC-SHA256 of `timestamp` + `token`
/// under the webhook signing key. Compared in constant time.
#[must_use]
pub fn verify_signature(token: &str, timestamp: &str, signature: &str, signing_key: &str) -> bool {
    if token.is_empty() || timestamp.is_empty() || signing_key.is_empty() {
        return false;
    }
    let Ok(expected) = hex::decode(signature.trim()) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(signing_key.as_bytes()) else {
        return false;
    };
    mac.update(timestamp.as_bytes());
    mac.update(token.as_bytes());
    mac.verify_slice(&expected).is_ok()
}

/// One inbound email as posted by Mailgun.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MailgunMessage {
    /// Mailgun's single-use token.
    pub token: String,
    /// Unix seconds when Mailgun signed the request.
    pub timestamp: String,
    /// Hex HMAC over `timestamp` + `token`.
    pub signature: String,
    /// The address the email was delivered to.
    pub recipient: String,
    /// The envelope sender (for a Gmail auto-forward, the forwarding account).
    pub sender: String,
    /// The `From` header.
    pub from: String,
    /// The `Subject` header.
    pub subject: String,
    /// The plain-text body, when the email has one.
    pub body_plain: String,
    /// The HTML body, when the email has one.
    pub body_html: String,
    /// Every header, in order.
    pub headers: Vec<(String, String)>,
}

impl MailgunMessage {
    /// Build from the posted form fields. Unknown fields are ignored; a
    /// malformed `message-headers` value leaves the per-header fields.
    #[must_use]
    pub fn from_fields<I>(fields: I) -> Self
    where
        I: IntoIterator<Item = (String, String)>,
    {
        let mut m = Self::default();
        let mut loose_headers = Vec::new();
        for (name, value) in fields {
            match name.as_str() {
                "token" => m.token = value,
                "timestamp" => m.timestamp = value,
                "signature" => m.signature = value,
                "recipient" => m.recipient = value,
                "sender" => m.sender = value,
                "from" => m.from = value,
                "subject" => m.subject = value,
                "body-plain" => m.body_plain = value,
                "body-html" => m.body_html = value,
                "message-headers" => {
                    if let Ok(pairs) = serde_json::from_str::<Vec<(String, String)>>(&value) {
                        m.headers = pairs;
                    }
                }
                other if other.chars().next().is_some_and(char::is_uppercase) => {
                    loose_headers.push((name, value));
                }
                _ => {}
            }
        }
        if m.headers.is_empty() {
            m.headers = loose_headers;
        }
        if m.from.is_empty()
            && let Some(from) = m.header("From").map(str::to_owned)
        {
            m.from = from;
        }
        if m.subject.is_empty()
            && let Some(subject) = m.header("Subject").map(str::to_owned)
        {
            m.subject = subject;
        }
        m
    }

    /// The first header named `name` (case-insensitive).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Every header named `name` (case-insensitive).
    pub fn headers_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.headers
            .iter()
            .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The email's `Message-Id`, trimmed; `None` when missing.
    #[must_use]
    pub fn message_id(&self) -> Option<String> {
        self.header("Message-Id")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    }

    /// Whether Mailgun signed the request at most [`MAX_REQUEST_AGE_HOURS`]
    /// before `now` (and not in the future beyond clock skew).
    #[must_use]
    pub fn is_fresh(&self, now: DateTime<Utc>) -> bool {
        let Ok(secs) = self.timestamp.trim().parse::<i64>() else {
            return false;
        };
        let Some(signed) = DateTime::<Utc>::from_timestamp(secs, 0) else {
            return false;
        };
        let age = now - signed;
        age <= chrono::Duration::hours(MAX_REQUEST_AGE_HOURS)
            && age >= -chrono::Duration::minutes(5)
    }

    /// The bare address in the `From` header, lowercase.
    #[must_use]
    pub fn from_address(&self) -> String {
        bare_address(&self.from)
    }

    /// Whether the `From` address is at `domain` or one of its subdomains.
    #[must_use]
    pub fn from_domain_is(&self, domain: &str) -> bool {
        address_domain_is(&self.from_address(), domain)
    }

    /// Whether `forwarder` (the owner's mail account) forwarded this email:
    /// the envelope sender is that account (Gmail auto-forwards send as
    /// `name+caf_=...@gmail.com`), or Gmail's `X-Forwarded-For` header names it.
    #[must_use]
    pub fn forwarded_by(&self, forwarder: &str) -> bool {
        let want = normalize_mailbox(forwarder);
        if want.is_empty() {
            return false;
        }
        if normalize_mailbox(&self.sender) == want {
            return true;
        }
        self.headers_named("X-Forwarded-For").any(|v| {
            v.split_whitespace()
                .next()
                .is_some_and(|first| normalize_mailbox(first) == want)
        })
    }

    /// Whether any authentication result on the email reports a DMARC failure
    /// for its `From` domain.
    #[must_use]
    pub fn dmarc_failed(&self) -> bool {
        [
            "Authentication-Results",
            "ARC-Authentication-Results",
            "X-Mailgun-Dmarc",
        ]
        .iter()
        .flat_map(|name| self.headers_named(name))
        .any(|v| {
            let lower = v.to_ascii_lowercase();
            lower.contains("dmarc=fail") || lower.contains("dmarc=temperror")
        })
    }

    /// The best readable body: the plain-text part, else the HTML part as
    /// text.
    #[must_use]
    pub fn body_text(&self) -> String {
        if self.body_plain.trim().is_empty() {
            super::html::html_to_text(&self.body_html)
        } else {
            self.body_plain.clone()
        }
    }
}

/// `"Name <a@b.com>"` → `"a@b.com"`, lowercase.
#[must_use]
pub fn bare_address(raw: &str) -> String {
    let inner = match (raw.rfind('<'), raw.rfind('>')) {
        (Some(start), Some(end)) if start < end => &raw[start + 1..end],
        _ => raw,
    };
    inner.trim().to_ascii_lowercase()
}

/// Whether `address` is at `domain` or a subdomain of it.
#[must_use]
pub fn address_domain_is(address: &str, domain: &str) -> bool {
    let Some((_, host)) = address.rsplit_once('@') else {
        return false;
    };
    let host = host.trim().to_ascii_lowercase();
    let domain = domain.trim().to_ascii_lowercase();
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// A mailbox reduced to the account it delivers to: lowercase, any `+tag`
/// dropped, and for Gmail the dots in the name ignored (Gmail treats
/// `a.b@gmail.com` and `ab@gmail.com` as one account).
#[must_use]
pub fn normalize_mailbox(raw: &str) -> String {
    let addr = bare_address(raw);
    let Some((local, host)) = addr.rsplit_once('@') else {
        return String::new();
    };
    let local = local.split('+').next().unwrap_or_default();
    let host = if host == "googlemail.com" {
        "gmail.com"
    } else {
        host
    };
    let local = if host == "gmail.com" {
        local.replace('.', "")
    } else {
        local.to_owned()
    };
    if local.is_empty() {
        return String::new();
    }
    format!("{local}@{host}")
}

#[cfg(test)]
#[path = "mailgun_tests.rs"]
mod tests;
