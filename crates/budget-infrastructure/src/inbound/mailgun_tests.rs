#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

/// A made-up owner account; real addresses never go in fixtures.
const OWNER: &str = "budget.owner@gmail.com";

fn sign(key: &str, timestamp: &str, token: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
    mac.update(timestamp.as_bytes());
    mac.update(token.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

#[test]
fn only_mailgun_signature_under_the_key_verifies() {
    let sig = sign("key-1", "1800000000", "tok");
    assert!(verify_signature("tok", "1800000000", &sig, "key-1"));
    assert!(
        !verify_signature("tok", "1800000000", &sig, "key-2"),
        "wrong key"
    );
    assert!(
        !verify_signature("tok2", "1800000000", &sig, "key-1"),
        "other token"
    );
    assert!(
        !verify_signature("tok", "1800000001", &sig, "key-1"),
        "other time"
    );
    assert!(
        !verify_signature("tok", "1800000000", "zz", "key-1"),
        "not hex"
    );
    assert!(!verify_signature("tok", "1800000000", &sig, ""), "no key");
    assert!(
        !verify_signature("", "1800000000", &sig, "key-1"),
        "no token"
    );
}

fn fields() -> Vec<(String, String)> {
    let headers = serde_json::to_string(&vec![
        ("Message-Id", "<abc@amazon.com>"),
        ("From", "\"Amazon.com\" <auto-confirm@amazon.com>"),
        (
            "X-Forwarded-For",
            "budget.owner@gmail.com amazon-x@mg.example.test",
        ),
        (
            "ARC-Authentication-Results",
            "i=1; mx.google.com; dkim=pass header.i=@amazon.com; dmarc=pass header.from=amazon.com",
        ),
    ])
    .unwrap();
    vec![
        ("token".into(), "tok".into()),
        ("timestamp".into(), "1800000000".into()),
        ("signature".into(), "aa".into()),
        ("recipient".into(), "amazon-x@mg.example.test".into()),
        (
            "sender".into(),
            "budgetowner+caf_=amazon-x=mg.example.test@gmail.com".into(),
        ),
        (
            "from".into(),
            "\"Amazon.com\" <auto-confirm@amazon.com>".into(),
        ),
        ("subject".into(), "Your Amazon.com order #112-1".into()),
        ("body-plain".into(), "Order Total: $48.20".into()),
        ("message-headers".into(), headers),
    ]
}

#[test]
fn fields_become_a_message() {
    let m = MailgunMessage::from_fields(fields());
    assert_eq!(m.token, "tok");
    assert_eq!(m.message_id().as_deref(), Some("<abc@amazon.com>"));
    assert_eq!(m.from_address(), "auto-confirm@amazon.com");
    assert!(m.from_domain_is("amazon.com"));
    assert!(!m.from_domain_is("mazon.com"));
    assert_eq!(m.body_text(), "Order Total: $48.20");
    assert!(!m.dmarc_failed());
}

#[test]
fn per_header_fields_stand_in_for_a_missing_header_list() {
    let m = MailgunMessage::from_fields(vec![
        ("Message-Id".to_owned(), "<x@y>".to_owned()),
        ("From".to_owned(), "a@b.com".to_owned()),
    ]);
    assert_eq!(m.message_id().as_deref(), Some("<x@y>"));
    assert_eq!(m.from, "a@b.com");
}

#[test]
fn the_owners_gmail_forward_is_recognised_and_strangers_are_not() {
    let m = MailgunMessage::from_fields(fields());
    assert!(m.forwarded_by(OWNER));
    assert!(
        m.forwarded_by("Budget.Owner@googlemail.com"),
        "dots and alias"
    );
    assert!(!m.forwarded_by("someone@gmail.com"));
    assert!(!m.forwarded_by(""));

    let stranger = MailgunMessage::from_fields(vec![
        ("sender".to_owned(), "attacker@evil.test".to_owned()),
        ("from".to_owned(), "auto-confirm@amazon.com".to_owned()),
    ]);
    assert!(!stranger.forwarded_by(OWNER));
}

#[test]
fn a_dmarc_failure_anywhere_is_reported() {
    let m = MailgunMessage::from_fields(fields());
    assert!(!m.dmarc_failed());
    let mut bad = m;
    bad.headers.push((
        "Authentication-Results".into(),
        "mx; dmarc=fail (p=reject) header.from=amazon.com".into(),
    ));
    assert!(bad.dmarc_failed());
}

#[test]
fn freshness_allows_a_day_of_retries_and_a_little_clock_skew() {
    let m = MailgunMessage::from_fields(fields());
    let signed = DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap();
    assert!(m.is_fresh(signed));
    assert!(m.is_fresh(signed + chrono::Duration::hours(8)));
    assert!(!m.is_fresh(signed + chrono::Duration::hours(25)));
    assert!(m.is_fresh(signed - chrono::Duration::minutes(4)));
    assert!(!m.is_fresh(signed - chrono::Duration::minutes(6)));
    let mut garbled = m;
    garbled.timestamp = "soon".into();
    assert!(!garbled.is_fresh(signed));
}

#[test]
fn html_only_bodies_are_read_as_text() {
    let m = MailgunMessage::from_fields(vec![(
        "body-html".to_owned(),
        "<p>Order Total:</p><p>$48.20</p>".to_owned(),
    )]);
    assert_eq!(m.body_text(), "Order Total:\n$48.20");
}
