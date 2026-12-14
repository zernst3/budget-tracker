//! Mapper: `budget-entities::inbound_emails::Model` ↔
//! `budget-domain::inbound_email::InboundEmail`. Rows are written by the
//! repository's own statements (insert, claim, finish); only the read
//! direction maps here, and only for a finished row.

use chrono::Utc;

use budget_domain::ids::{InboundEmailId, TransactionId, UserId};
use budget_domain::inbound_email::{
    InboundEmail, InboundEmailKind, InboundEmailOutcome, InboundEmailStatus,
};
use budget_domain::money::Money;

use budget_entities::inbound_emails as e;

const fn kind_to_domain(k: e::InboundEmailKind) -> InboundEmailKind {
    match k {
        e::InboundEmailKind::Order => InboundEmailKind::Order,
        e::InboundEmailKind::Shipment => InboundEmailKind::Shipment,
        e::InboundEmailKind::Cancellation => InboundEmailKind::Cancellation,
        e::InboundEmailKind::Refund => InboundEmailKind::Refund,
        e::InboundEmailKind::ForwardingConfirmation => InboundEmailKind::ForwardingConfirmation,
        e::InboundEmailKind::Other => InboundEmailKind::Other,
    }
}

const fn outcome_to_domain(o: e::InboundEmailOutcome) -> InboundEmailOutcome {
    match o {
        e::InboundEmailOutcome::Applied => InboundEmailOutcome::Applied,
        e::InboundEmailOutcome::AlreadyApplied => InboundEmailOutcome::AlreadyApplied,
        e::InboundEmailOutcome::Ignored => InboundEmailOutcome::Ignored,
        e::InboundEmailOutcome::NeedsReview => InboundEmailOutcome::NeedsReview,
    }
}

/// Row → domain, for a finished row. `None` for a row not done yet (it has no
/// kind or outcome).
#[must_use]
pub fn model_to_domain(m: e::Model) -> Option<InboundEmail> {
    let (kind, outcome) = (m.kind?, m.outcome?);
    Some(InboundEmail {
        id: InboundEmailId::new(m.id),
        user_id: UserId::new(m.user_id),
        message_id: m.message_id,
        mailgun_token: m.mailgun_token,
        received_at: m.received_at.with_timezone(&Utc),
        sender: m.sender,
        subject: m.subject,
        kind: kind_to_domain(kind),
        outcome: outcome_to_domain(outcome),
        order_number: m.order_number,
        transaction_id: m.transaction_id.map(TransactionId::new),
        detail: m.detail,
        reviewed_at: m.reviewed_at.map(|t| t.with_timezone(&Utc)),
        email_date: m.email_date,
        suggested_amount: m.suggested_amount.map(Money::from_decimal),
    })
}

/// The stored status label to the domain status (`None`: unknown label).
#[must_use]
pub fn status_from_label(label: &str) -> Option<InboundEmailStatus> {
    match label {
        "received" => Some(InboundEmailStatus::Received),
        "reading" => Some(InboundEmailStatus::Reading),
        "done" => Some(InboundEmailStatus::Done),
        _ => None,
    }
}

/// The domain kind to its stored label (the pg-enum value).
#[must_use]
pub fn kind_label(k: InboundEmailKind) -> &'static str {
    match k {
        InboundEmailKind::Order => "order",
        InboundEmailKind::Shipment => "shipment",
        InboundEmailKind::Cancellation => "cancellation",
        InboundEmailKind::Refund => "refund",
        InboundEmailKind::ForwardingConfirmation => "forwarding_confirmation",
        InboundEmailKind::Other => "other",
    }
}

/// The domain outcome to its stored label (the pg-enum value).
#[must_use]
pub fn outcome_label(o: InboundEmailOutcome) -> &'static str {
    match o {
        InboundEmailOutcome::Applied => "applied",
        InboundEmailOutcome::AlreadyApplied => "already_applied",
        InboundEmailOutcome::Ignored => "ignored",
        InboundEmailOutcome::NeedsReview => "needs_review",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use chrono::DateTime;
    use sea_orm::{ActiveEnum, Iterable};

    fn model(
        kind: Option<e::InboundEmailKind>,
        outcome: Option<e::InboundEmailOutcome>,
    ) -> e::Model {
        let now = DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap();
        e::Model {
            id: uuid::Uuid::new_v4(),
            user_id: uuid::Uuid::new_v4(),
            message_id: "<m@x>".into(),
            mailgun_token: "tok".into(),
            received_at: now.into(),
            sender: "me@example.test".into(),
            subject: "Your Amazon.com order".into(),
            kind,
            outcome,
            order_number: Some("123-1234567-1234567".into()),
            transaction_id: None,
            detail: None,
            reviewed_at: None,
            status: "done".into(),
            attempts: 1,
            next_attempt_at: None,
            claimed_until: None,
            last_error: None,
            from_address: None,
            email_text: None,
            email_date: None,
            suggested_amount: None,
        }
    }

    #[test]
    fn a_finished_row_maps_to_a_record() {
        let m = model(
            Some(e::InboundEmailKind::Order),
            Some(e::InboundEmailOutcome::Applied),
        );
        let v = model_to_domain(m.clone()).unwrap();
        assert_eq!(v.message_id, "<m@x>");
        assert_eq!(v.kind, InboundEmailKind::Order);
        assert_eq!(v.outcome, InboundEmailOutcome::Applied);
        assert_eq!(v.order_number.as_deref(), Some("123-1234567-1234567"));
    }

    #[test]
    fn a_row_not_done_yet_is_not_a_record() {
        assert!(model_to_domain(model(None, None)).is_none());
    }

    #[test]
    fn status_and_enum_labels_match_the_database() {
        assert_eq!(
            status_from_label("received"),
            Some(InboundEmailStatus::Received)
        );
        assert_eq!(
            status_from_label("reading"),
            Some(InboundEmailStatus::Reading)
        );
        assert_eq!(status_from_label("done"), Some(InboundEmailStatus::Done));
        assert_eq!(status_from_label("other"), None);
        for k in e::InboundEmailKind::iter() {
            assert_eq!(kind_label(kind_to_domain(k)), k.to_value());
        }
        for o in e::InboundEmailOutcome::iter() {
            assert_eq!(outcome_label(outcome_to_domain(o)), o.to_value());
        }
    }
}
