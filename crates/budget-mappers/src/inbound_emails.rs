//! Mapper: `budget-entities::inbound_emails::Model` ↔
//! `budget-domain::inbound_email::InboundEmail`. Total in both directions: the
//! row carries no validated newtype.

use chrono::Utc;
use sea_orm::ActiveValue::Set;

use budget_domain::ids::{InboundEmailId, TransactionId, UserId};
use budget_domain::inbound_email::{InboundEmail, InboundEmailKind, InboundEmailOutcome};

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

const fn kind_to_entity(k: InboundEmailKind) -> e::InboundEmailKind {
    match k {
        InboundEmailKind::Order => e::InboundEmailKind::Order,
        InboundEmailKind::Shipment => e::InboundEmailKind::Shipment,
        InboundEmailKind::Cancellation => e::InboundEmailKind::Cancellation,
        InboundEmailKind::Refund => e::InboundEmailKind::Refund,
        InboundEmailKind::ForwardingConfirmation => e::InboundEmailKind::ForwardingConfirmation,
        InboundEmailKind::Other => e::InboundEmailKind::Other,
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

const fn outcome_to_entity(o: InboundEmailOutcome) -> e::InboundEmailOutcome {
    match o {
        InboundEmailOutcome::Applied => e::InboundEmailOutcome::Applied,
        InboundEmailOutcome::AlreadyApplied => e::InboundEmailOutcome::AlreadyApplied,
        InboundEmailOutcome::Ignored => e::InboundEmailOutcome::Ignored,
        InboundEmailOutcome::NeedsReview => e::InboundEmailOutcome::NeedsReview,
    }
}

/// Row → domain.
#[must_use]
pub fn model_to_domain(m: e::Model) -> InboundEmail {
    InboundEmail {
        id: InboundEmailId::new(m.id),
        user_id: UserId::new(m.user_id),
        message_id: m.message_id,
        mailgun_token: m.mailgun_token,
        received_at: m.received_at.with_timezone(&Utc),
        sender: m.sender,
        subject: m.subject,
        kind: kind_to_domain(m.kind),
        outcome: outcome_to_domain(m.outcome),
        order_number: m.order_number,
        transaction_id: m.transaction_id.map(TransactionId::new),
        detail: m.detail,
        reviewed_at: m.reviewed_at.map(|t| t.with_timezone(&Utc)),
    }
}

/// Domain → `ActiveModel` for insert or update.
#[must_use]
pub fn domain_to_active_model(v: &InboundEmail) -> e::ActiveModel {
    e::ActiveModel {
        id: Set(v.id.value()),
        user_id: Set(v.user_id.value()),
        message_id: Set(v.message_id.clone()),
        mailgun_token: Set(v.mailgun_token.clone()),
        received_at: Set(v.received_at.into()),
        sender: Set(v.sender.clone()),
        subject: Set(v.subject.clone()),
        kind: Set(kind_to_entity(v.kind)),
        outcome: Set(outcome_to_entity(v.outcome)),
        order_number: Set(v.order_number.clone()),
        transaction_id: Set(v.transaction_id.map(|t| t.value())),
        detail: Set(v.detail.clone()),
        reviewed_at: Set(v.reviewed_at.map(Into::into)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use chrono::DateTime;
    use sea_orm::Iterable;

    #[test]
    fn every_kind_and_outcome_round_trips() {
        for k in e::InboundEmailKind::iter() {
            assert_eq!(kind_to_entity(kind_to_domain(k)), k);
        }
        for o in e::InboundEmailOutcome::iter() {
            assert_eq!(outcome_to_entity(outcome_to_domain(o)), o);
        }
    }

    #[test]
    fn a_record_round_trips() {
        let now = DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap();
        let v = InboundEmail {
            id: InboundEmailId::new(uuid::Uuid::new_v4()),
            user_id: UserId::new(uuid::Uuid::new_v4()),
            message_id: "<m@x>".into(),
            mailgun_token: "tok".into(),
            received_at: now,
            sender: "me@example.test".into(),
            subject: "Your Amazon.com order".into(),
            kind: InboundEmailKind::Order,
            outcome: InboundEmailOutcome::Applied,
            order_number: Some("112-1".into()),
            transaction_id: Some(TransactionId::new(uuid::Uuid::new_v4())),
            detail: None,
            reviewed_at: Some(now),
        };
        let a = domain_to_active_model(&v);
        let m = e::Model {
            id: a.id.clone().unwrap(),
            user_id: a.user_id.clone().unwrap(),
            message_id: a.message_id.clone().unwrap(),
            mailgun_token: a.mailgun_token.clone().unwrap(),
            received_at: a.received_at.clone().unwrap(),
            sender: a.sender.clone().unwrap(),
            subject: a.subject.clone().unwrap(),
            kind: a.kind.clone().unwrap(),
            outcome: a.outcome.clone().unwrap(),
            order_number: a.order_number.clone().unwrap(),
            transaction_id: a.transaction_id.clone().unwrap(),
            detail: a.detail.clone().unwrap(),
            reviewed_at: a.reviewed_at.clone().unwrap(),
        };
        assert_eq!(model_to_domain(m), v);
    }
}
