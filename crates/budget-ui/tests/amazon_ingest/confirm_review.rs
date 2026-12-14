//! Confirming an order-like Amazon review item from `/pending`: uses the same
//! order path as automatic emails, pre-fills from `suggested_amount`, refuses
//! non-order items and bad amounts, and never duplicates a charge.

use budget_domain::enums::TransactionStatus;
use budget_domain::inbound_email::{
    AmazonEmail, EmailFinish, InboundEmailKind, InboundEmailOutcome, InboundEmailRepository as _,
    InboundEmailStatus,
};
use budget_domain::money::Money;
use budget_ui::amazon_ingest::worker;
use budget_ui::services::amazon_emails::{confirm_review_in_state, review_dto};

use crate::harness::{Rig, ScriptedReader, order, received_row, settle};

fn order_review_reader(
    order_number: Option<&str>,
    suggested: Option<i64>,
) -> std::sync::Arc<ScriptedReader> {
    ScriptedReader::always(Ok(AmazonEmail::Unreadable {
        reason: "the amount is not written in the email.".into(),
        order_like: true,
        order_number: order_number.map(str::to_owned),
        suggested_amount: suggested.map(Money::from_minor),
    }))
}

#[tokio::test(start_paused = true)]
async fn confirming_an_order_review_creates_one_settled_charge_and_closes_it() {
    let rig = Rig::new(order_review_reader(
        Some("114-1234567-7654321"),
        Some(4_820),
    ));
    rig.deliver("tok-1", "<ord-1@example.com>", "Ordered: \"USB-C Hub\"")
        .await;
    settle().await;

    let reviews = rig
        .inbound
        .list_open_reviews(rig.state.user_id)
        .await
        .unwrap();
    assert_eq!(reviews.len(), 1);
    let dto = review_dto(reviews[0].clone());
    assert!(dto.can_confirm);
    assert_eq!(dto.suggested_amount.as_deref(), Some("48.20"));

    // Confirm with the pre-filled amount.
    confirm_review_in_state(&rig.state, rig.state.user_id, reviews[0].id, "48.20")
        .await
        .unwrap();

    let txns = rig.ledger.rows();
    assert_eq!(txns.len(), 1);
    assert_eq!(txns[0].status, TransactionStatus::Settled);
    assert_eq!(txns[0].amount, Money::from_minor(-4_820));
    assert_eq!(txns[0].description, "Amazon order 114-1234567-7654321");
    assert_eq!(
        txns[0].plaid_transaction_id.as_deref(),
        Some("amazon:114-1234567-7654321")
    );
    assert!(txns[0].category_id.is_none());

    // Review item is closed as applied and linked to the created row.
    assert!(
        rig.inbound
            .list_open_reviews(rig.state.user_id)
            .await
            .unwrap()
            .is_empty()
    );
    let closed = rig
        .inbound
        .find(rig.state.user_id, reviews[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(closed.outcome, InboundEmailOutcome::Applied);
    assert_eq!(closed.transaction_id, Some(txns[0].id));
    assert!(closed.reviewed_at.is_some());

    // Confirming a second time is idempotent and never adds a second charge.
    confirm_review_in_state(&rig.state, rig.state.user_id, reviews[0].id, "48.20")
        .await
        .unwrap();
    assert_eq!(rig.ledger.rows().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn confirming_without_an_order_number_uses_the_message_id_key() {
    let rig = Rig::new(order_review_reader(None, None));
    rig.deliver("tok-1", "<no-num@example.com>", "Ordered: \"Cable\"")
        .await;
    settle().await;

    let reviews = rig
        .inbound
        .list_open_reviews(rig.state.user_id)
        .await
        .unwrap();
    assert_eq!(reviews.len(), 1);
    let dto = review_dto(reviews[0].clone());
    assert!(dto.can_confirm);
    assert_eq!(dto.suggested_amount, None);

    confirm_review_in_state(&rig.state, rig.state.user_id, reviews[0].id, "19.95")
        .await
        .unwrap();

    let txns = rig.ledger.rows();
    assert_eq!(txns.len(), 1);
    assert_eq!(
        txns[0].plaid_transaction_id.as_deref(),
        Some("amazon:msg:<no-num@example.com>")
    );
    assert_eq!(txns[0].amount, Money::from_minor(-1_995));
    assert_eq!(txns[0].status, TransactionStatus::Settled);
}

#[tokio::test(start_paused = true)]
async fn confirming_alongside_an_automatic_order_never_doubles_the_charge() {
    // 1) Automatic order arrives first.
    let rig = Rig::new(ScriptedReader::always(Ok(order(
        "114-5555555-6666666",
        3_500,
    ))));
    rig.deliver("tok-auto", "<auto@example.com>", "Your Amazon.com order")
        .await;
    settle().await;
    assert_eq!(rig.ledger.rows().len(), 1);
    let auto_txn_id = rig.ledger.rows()[0].id;

    // 2) An open review item exists for the same order number.
    let mut review_row = received_row(rig.state.user_id, 2, rig.now());
    review_row.status = InboundEmailStatus::Done;
    review_row.email_text = None;
    review_row.from_address = None;
    review_row.finished = Some(EmailFinish {
        kind: InboundEmailKind::Order,
        outcome: InboundEmailOutcome::NeedsReview,
        order_number: Some("114-5555555-6666666".into()),
        transaction_id: None,
        detail: Some("shows no order total".into()),
        suggested_amount: Some(Money::from_minor(3_500)),
    });
    let review_id = review_row.id;
    rig.inbound.put(review_row);

    confirm_review_in_state(&rig.state, rig.state.user_id, review_id, "35.00")
        .await
        .unwrap();

    // Still only one charge, and review item resolved as AlreadyApplied.
    assert_eq!(rig.ledger.rows().len(), 1);
    let closed = rig
        .inbound
        .find(rig.state.user_id, review_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(closed.outcome, InboundEmailOutcome::AlreadyApplied);
    assert_eq!(closed.transaction_id, Some(auto_txn_id));

    // 3) Reverse order: confirm first, then automatic order arrives later.
    let rig2 = Rig::new(ScriptedReader::always(Ok(order(
        "114-7777777-8888888",
        2_250,
    ))));
    let mut rev2 = received_row(rig2.state.user_id, 3, rig2.now());
    rev2.status = InboundEmailStatus::Done;
    rev2.email_text = None;
    rev2.from_address = None;
    rev2.finished = Some(EmailFinish {
        kind: InboundEmailKind::Order,
        outcome: InboundEmailOutcome::NeedsReview,
        order_number: Some("114-7777777-8888888".into()),
        transaction_id: None,
        detail: Some("shows no order total".into()),
        suggested_amount: None,
    });
    let rev2_id = rev2.id;
    rig2.inbound.put(rev2);
    confirm_review_in_state(&rig2.state, rig2.state.user_id, rev2_id, "22.50")
        .await
        .unwrap();
    assert_eq!(rig2.ledger.rows().len(), 1);

    // Later automatic email for the same order number finds the confirmed row.
    let later = received_row(rig2.state.user_id, 4, rig2.now());
    let later_id = later.id;
    rig2.inbound.put(later);
    worker::process_once(&rig2.state, later_id).await;
    assert_eq!(rig2.ledger.rows().len(), 1);
    assert_eq!(
        rig2.inbound.row(later_id).finished.unwrap().outcome,
        InboundEmailOutcome::AlreadyApplied
    );
}

#[tokio::test(start_paused = true)]
async fn invalid_amounts_are_refused_and_leave_the_review_open() {
    let rig = Rig::new(order_review_reader(Some("114-1234567-7654321"), None));
    rig.deliver("tok-1", "<bad-amt@example.com>", "Ordered: \"Item\"")
        .await;
    settle().await;
    let id = rig
        .inbound
        .list_open_reviews(rig.state.user_id)
        .await
        .unwrap()[0]
        .id;

    for bad in ["", "   ", "0", "0.00", "-12.34", "12.345", "abc", "$"] {
        let err = confirm_review_in_state(&rig.state, rig.state.user_id, id, bad)
            .await
            .unwrap_err();
        assert_eq!(err.0, 400, "amount {bad:?} must be HTTP 400");
    }
    assert!(rig.ledger.rows().is_empty());
    assert_eq!(
        rig.inbound.list_open_reviews_len(rig.state.user_id).await,
        1
    );
}

#[tokio::test(start_paused = true)]
async fn non_order_review_items_have_no_confirm_box_and_are_refused() {
    let rig = Rig::new(ScriptedReader::always(Ok(AmazonEmail::unreadable(
        "\"Did you enjoy your purchase?\" is not an order, shipment, cancellation or refund email.",
    ))));
    rig.deliver(
        "tok-non-order",
        "<review-req@example.com>",
        "Did you enjoy your recent purchase? Review your purchase",
    )
    .await;
    settle().await;

    let reviews = rig
        .inbound
        .list_open_reviews(rig.state.user_id)
        .await
        .unwrap();
    assert_eq!(reviews.len(), 1);
    let dto = review_dto(reviews[0].clone());
    assert!(!dto.can_confirm, "non-order item must not show confirm box");
    assert_eq!(dto.suggested_amount, None);

    let err = confirm_review_in_state(&rig.state, rig.state.user_id, reviews[0].id, "15.00")
        .await
        .unwrap_err();
    assert_eq!(err.0, 400);
    assert!(rig.ledger.rows().is_empty());
}

#[tokio::test(start_paused = true)]
async fn pre_m0028_legacy_order_review_row_starts_empty_and_confirms() {
    let rig = Rig::new(order_review_reader(None, None));
    // Simulate a row written before m0028: kind = Other, order_number = None,
    // suggested_amount = None, but subject/detail clearly from an order.
    let mut legacy = received_row(rig.state.user_id, 99, rig.now());
    legacy.subject = "Ordered: \"Household Item\"".into();
    legacy.status = InboundEmailStatus::Done;
    legacy.email_text = None;
    legacy.from_address = None;
    legacy.finished = Some(EmailFinish {
        kind: InboundEmailKind::Other,
        outcome: InboundEmailOutcome::NeedsReview,
        order_number: None,
        transaction_id: None,
        detail: Some("\"Ordered: ...\": the amount $48.20 is not written in the email.".into()),
        suggested_amount: None,
    });
    let legacy_id = legacy.id;
    rig.inbound.put(legacy);

    let reviews = rig
        .inbound
        .list_open_reviews(rig.state.user_id)
        .await
        .unwrap();
    assert_eq!(reviews.len(), 1);
    let dto = review_dto(reviews[0].clone());
    assert!(
        dto.can_confirm,
        "legacy order review must offer confirm box"
    );
    assert_eq!(dto.suggested_amount, None, "legacy row starts empty");

    confirm_review_in_state(&rig.state, rig.state.user_id, legacy_id, "48.20")
        .await
        .unwrap();
    assert_eq!(rig.ledger.rows().len(), 1);
    assert_eq!(rig.ledger.rows()[0].amount, Money::from_minor(-4_820));
}
