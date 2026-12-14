//! What the request does: fast checks, save, answer. Never waits for the AI.

use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::http::StatusCode;

use budget_domain::inbound_email::{InboundEmailStatus, MAX_EMAIL_TEXT_BYTES};

use crate::harness::{HangingReader, Rig, ScriptedReader, order, settle};

/// Mailgun's webhook timeout.
const MAILGUN_BUDGET: Duration = Duration::from_secs(10);

/// THE BUG (2026-12-14 14:22:55Z): Gemini answered 503 and stalled, the read
/// ran inside the request, Mailgun hung up after 10 s, and nothing was saved.
/// The email must be saved and answered inside Mailgun's budget even when the
/// reader never returns.
#[tokio::test(start_paused = true)]
async fn a_reader_that_never_answers_cannot_stop_the_email_being_saved() {
    let reader = std::sync::Arc::new(HangingReader {
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let rig = Rig::new(reader);

    let answered = tokio::time::timeout(
        MAILGUN_BUDGET,
        rig.deliver("tok-1", "<order-1@example.com>", "Your Amazon.com order"),
    )
    .await
    .expect("the route answered within Mailgun's 10 s");

    assert_eq!(answered, StatusCode::OK);
    let rows = rig.inbound.rows();
    assert_eq!(rows.len(), 1, "the email is recorded");
    assert_eq!(rows[0].message_id, "<order-1@example.com>");
    assert!(rows[0].email_text.as_deref().unwrap().contains("$20.00"));
}

/// Gemini returning 503 (the reader fails fast): the email is still saved and
/// answered `200`; nothing asks Mailgun to retry.
#[tokio::test(start_paused = true)]
async fn a_reader_that_fails_does_not_make_the_route_answer_503() {
    let rig = Rig::new(ScriptedReader::always(Err("503 model busy".into())));

    let answered = rig
        .deliver("tok-1", "<order-1@example.com>", "Your Amazon.com order")
        .await;

    assert_eq!(answered, StatusCode::OK);
    assert_eq!(rig.inbound.rows().len(), 1);
}

/// Mailgun re-delivers one email many times (same token, then fresh tokens):
/// every delivery gets `200`, one row, one read, one ledger row.
#[tokio::test(start_paused = true)]
async fn a_retry_storm_leaves_one_row_one_read_one_charge() {
    let reader = ScriptedReader::always(Ok(order("123-1234567-1234567", 2_000)));
    let rig = Rig::new(reader.clone());

    for i in 0..30 {
        // Mailgun's own retry reuses the token; a later redelivery has a new one.
        let token = if i < 15 {
            "tok-same".to_owned()
        } else {
            format!("tok-{i}")
        };
        let status = rig
            .deliver(&token, "<order-1@example.com>", "Your Amazon.com order")
            .await;
        assert_eq!(status, StatusCode::OK, "delivery {i}");
        settle().await;
    }

    assert_eq!(rig.inbound.rows().len(), 1);
    assert_eq!(reader.calls(), 1, "the email is read once");
    assert_eq!(rig.ledger.rows().len(), 1, "one order, one charge");
}

/// Two deliveries of one email at the same moment: one wins the insert, the
/// other answers `200` too.
#[tokio::test(start_paused = true)]
async fn two_deliveries_at_the_same_moment_save_one_row() {
    let reader = ScriptedReader::always(Ok(order("123-1234567-1234567", 2_000)));
    let rig = Rig::new(reader.clone());

    let (a, b) = tokio::join!(
        rig.deliver("tok-a", "<order-1@example.com>", "Your Amazon.com order"),
        rig.deliver("tok-b", "<order-1@example.com>", "Your Amazon.com order"),
    );
    settle().await;

    assert_eq!((a, b), (StatusCode::OK, StatusCode::OK));
    assert_eq!(rig.inbound.rows().len(), 1);
    assert_eq!(reader.calls(), 1);
    assert_eq!(rig.ledger.rows().len(), 1);
}

/// The database is down when the email arrives: `503`, so Mailgun retries.
#[tokio::test(start_paused = true)]
async fn when_the_email_cannot_be_saved_mailgun_is_asked_to_retry() {
    let rig = Rig::new(ScriptedReader::always(Ok(order(
        "123-1234567-1234567",
        2_000,
    ))));
    rig.inbound.fail_insert.store(true, Ordering::SeqCst);

    let status = rig
        .deliver("tok-1", "<order-1@example.com>", "Your Amazon.com order")
        .await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(rig.inbound.rows().is_empty());
}

/// The old checks still run first: a stranger is refused and nothing is saved
/// or read; a replayed token on a different email is refused.
#[tokio::test(start_paused = true)]
async fn refused_requests_save_nothing() {
    let reader = ScriptedReader::always(Ok(order("123-1234567-1234567", 2_000)));
    let rig = Rig::new(reader.clone());

    let stranger = rig
        .deliver_with(
            "tok-1",
            "<x@example.com>",
            "Your Amazon.com order",
            "Order Total: $20.00",
            "stranger@example.com",
        )
        .await;
    assert_eq!(stranger, StatusCode::NOT_ACCEPTABLE);
    assert!(rig.inbound.rows().is_empty());

    assert_eq!(
        rig.deliver("tok-2", "<first@example.com>", "Your Amazon.com order")
            .await,
        StatusCode::OK
    );
    let replay = rig
        .deliver("tok-2", "<second@example.com>", "Your Amazon.com order")
        .await;
    assert_eq!(replay, StatusCode::NOT_ACCEPTABLE);
    settle().await;
    assert_eq!(rig.inbound.rows().len(), 1);
    assert_eq!(reader.calls(), 1);
}

/// An email longer than 256 KiB is saved cut to 256 KiB (not rejected).
#[tokio::test(start_paused = true)]
async fn a_huge_email_is_saved_cut_to_256_kib() {
    let rig = Rig::new(std::sync::Arc::new(HangingReader {
        calls: std::sync::atomic::AtomicUsize::new(0),
    }));
    let body = "x".repeat(MAX_EMAIL_TEXT_BYTES + 5_000);

    let status = rig
        .deliver_with(
            "tok-1",
            "<big@example.com>",
            "Your Amazon.com order",
            &body,
            crate::harness::FORWARDER,
        )
        .await;

    assert_eq!(status, StatusCode::OK);
    let row = &rig.inbound.rows()[0];
    assert_eq!(
        row.email_text.as_deref().unwrap().len(),
        MAX_EMAIL_TEXT_BYTES
    );
    assert_eq!(row.status, InboundEmailStatus::Received);
}
