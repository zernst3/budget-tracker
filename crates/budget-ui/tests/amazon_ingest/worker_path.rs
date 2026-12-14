//! What the worker does after the answer: claim, read, apply, finish, retry,
//! give up, resume after a restart. Time is virtual.

use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::Duration as ChronoDuration;

use budget_domain::inbound_email::{
    InboundEmailOutcome, InboundEmailRepository as _, InboundEmailStatus,
};
use budget_ui::amazon_ingest::worker::{self, Step};

use crate::harness::{Rig, ScriptedReader, order, received_row, settle};

fn happy_reader() -> std::sync::Arc<ScriptedReader> {
    ScriptedReader::always(Ok(order("123-1234567-1234567", 2_000)))
}

#[tokio::test(start_paused = true)]
async fn a_saved_email_is_read_applied_and_finished_with_its_text_cleared() {
    let reader = happy_reader();
    let rig = Rig::new(reader.clone());

    rig.deliver("tok-1", "<order-1@example.com>", "Your Amazon.com order")
        .await;
    settle().await;

    let row = &rig.inbound.rows()[0];
    assert_eq!(row.status, InboundEmailStatus::Done);
    assert_eq!(
        row.finished.as_ref().unwrap().outcome,
        InboundEmailOutcome::Applied
    );
    assert!(
        row.email_text.is_none() && row.from_address.is_none(),
        "text cleared"
    );
    assert_eq!(rig.ledger.rows().len(), 1);
    assert_eq!(
        rig.ledger.rows()[0].plaid_transaction_id.as_deref(),
        Some("amazon:123-1234567-1234567")
    );
}

/// The worker and the startup sweep race for one row: one claim wins, the
/// reader is called once.
#[tokio::test(start_paused = true)]
async fn only_one_of_two_racing_workers_claims_the_row() {
    let reader = ScriptedReader::slow(
        Ok(order("123-1234567-1234567", 2_000)),
        Duration::from_secs(30),
    );
    let rig = Rig::new(reader.clone());
    let row = received_row(rig.state.user_id, 1, rig.now());
    let id = row.id;
    rig.inbound.put(row);

    let (a, b) = tokio::join!(
        worker::process_once(&rig.state, id),
        worker::process_once(&rig.state, id)
    );

    let mut steps = [a, b];
    steps.sort_by_key(|s| matches!(s, Step::Finished));
    assert_eq!(steps, [Step::Skipped, Step::Finished]);
    assert_eq!(reader.calls(), 1, "the reader ran once");
    assert_eq!(rig.ledger.rows().len(), 1);
}

/// A failed read is retried after 1, 2, 5, 10, 30 minutes, then hourly, all in
/// memory, and succeeds as soon as the reader does.
#[tokio::test(start_paused = true)]
async fn a_transient_failure_is_retried_with_backoff_and_then_succeeds() {
    let reader = happy_reader();
    {
        let mut script = reader.script.lock().unwrap();
        for _ in 0..3 {
            script.push_back(Err("503 model busy".into()));
        }
    }
    let rig = Rig::new(reader.clone());
    rig.deliver("tok-1", "<order-1@example.com>", "Your Amazon.com order")
        .await;
    settle().await;

    // First failure: released as `received`, due 1 minute later.
    let row = rig.inbound.rows()[0].clone();
    assert_eq!(row.status, InboundEmailStatus::Received);
    assert_eq!(row.attempts, 1);
    assert_eq!(
        row.next_attempt_at,
        Some(rig.now() + ChronoDuration::minutes(1))
    );
    assert!(row.last_error.as_deref().unwrap().contains("503"));

    tokio::time::sleep(Duration::from_hours(1)).await;
    settle().await;

    let row = rig.inbound.rows()[0].clone();
    assert_eq!(row.status, InboundEmailStatus::Done);
    assert_eq!(row.attempts, 4, "3 failures then the read that worked");
    assert_eq!(reader.calls(), 4);
}

/// After 6 hours of failures the email becomes a review item on /pending, with
/// its text cleared.
#[tokio::test(start_paused = true)]
async fn after_six_hours_it_becomes_a_review_item() {
    let reader = ScriptedReader::always(Err("503 model busy".into()));
    let rig = Rig::new(reader.clone());
    rig.deliver("tok-1", "<order-1@example.com>", "Your Amazon.com order")
        .await;

    tokio::time::sleep(Duration::from_hours(5)).await;
    settle().await;
    assert_eq!(
        rig.inbound.rows()[0].status,
        InboundEmailStatus::Received,
        "still retrying at 5 h"
    );
    assert!(rig.inbound.list_open_reviews_len(rig.state.user_id).await == 0);

    tokio::time::sleep(Duration::from_hours(2)).await;
    settle().await;

    let row = rig.inbound.rows()[0].clone();
    assert_eq!(row.status, InboundEmailStatus::Done);
    let finish = row.finished.unwrap();
    assert_eq!(finish.outcome, InboundEmailOutcome::NeedsReview);
    assert!(
        finish
            .detail
            .unwrap()
            .contains("could not be read after hours")
    );
    assert!(row.email_text.is_none());
    assert_eq!(
        rig.inbound.list_open_reviews_len(rig.state.user_id).await,
        1
    );
    assert!(rig.ledger.rows().is_empty());
}

/// A restart killed the tasks: the one sweep at boot resumes a `received` row
/// and a `reading` row whose claim expired, and leaves a live claim alone until
/// it lapses.
#[tokio::test(start_paused = true)]
async fn the_startup_sweep_resumes_received_and_expired_reading_rows() {
    let reader = ScriptedReader::always(Ok(order("123-1234567-1234567", 2_000)));
    let rig = Rig::new(reader.clone());
    let user = rig.state.user_id;
    let now = rig.now();

    let mut received = received_row(user, 1, now - ChronoDuration::minutes(30));
    received.next_attempt_at = Some(now - ChronoDuration::minutes(1));
    let mut expired = received_row(user, 2, now - ChronoDuration::minutes(20));
    expired.status = InboundEmailStatus::Reading;
    expired.attempts = 1;
    expired.claimed_until = Some(now - ChronoDuration::minutes(1));
    let mut live = received_row(user, 3, now - ChronoDuration::minutes(10));
    live.status = InboundEmailStatus::Reading;
    live.attempts = 1;
    live.claimed_until = Some(now + ChronoDuration::minutes(3));
    let mut done = received_row(user, 4, now - ChronoDuration::hours(2));
    done.status = InboundEmailStatus::Done;
    let (id_live, id_done) = (live.id, done.id);
    for r in [received, expired, live, done] {
        rig.inbound.put(r);
    }

    let resumed = worker::resume_unfinished(&rig.state).await.unwrap();
    settle().await;

    assert_eq!(resumed, 3, "the finished row is not touched");
    let by_status = |s| rig.inbound.rows().iter().filter(|r| r.status == s).count();
    assert_eq!(
        by_status(InboundEmailStatus::Done),
        3,
        "two resumed, one already done"
    );
    assert_eq!(
        rig.inbound.row(id_live).status,
        InboundEmailStatus::Reading,
        "live claim respected"
    );

    tokio::time::sleep(Duration::from_mins(4)).await;
    settle().await;
    assert_eq!(
        rig.inbound.row(id_live).status,
        InboundEmailStatus::Done,
        "after its claim lapsed"
    );
    assert_eq!(rig.inbound.row(id_done).attempts, 0);
}

/// Nothing pending means no database query: not at boot with an empty table
/// beyond the one sweep, and not in the days after an email is finished.
#[tokio::test(start_paused = true)]
async fn an_idle_app_makes_no_database_queries() {
    let rig = Rig::new(happy_reader());

    assert_eq!(worker::resume_unfinished(&rig.state).await.unwrap(), 0);
    assert_eq!(rig.inbound.calls(), 1, "one query at boot");
    tokio::time::sleep(Duration::from_hours(48)).await;
    assert_eq!(rig.inbound.calls(), 1, "and none afterwards");

    rig.deliver("tok-1", "<order-1@example.com>", "Your Amazon.com order")
        .await;
    settle().await;
    let after_email = rig.inbound.calls();
    tokio::time::sleep(Duration::from_hours(48)).await;
    settle().await;
    assert_eq!(
        rig.inbound.calls(),
        after_email,
        "no polling once it is done"
    );
}

/// The same order in two different emails is one charge.
#[tokio::test(start_paused = true)]
async fn the_same_order_in_two_emails_is_charged_once() {
    let rig = Rig::new(happy_reader());

    rig.deliver("tok-1", "<confirmation@example.com>", "Ordered: a thing")
        .await;
    settle().await;
    rig.deliver("tok-2", "<reminder@example.com>", "Your Amazon.com order")
        .await;
    settle().await;

    assert_eq!(rig.ledger.rows().len(), 1);
    let rows = rig.inbound.rows();
    assert_eq!(rows.len(), 2);
    let outcomes: Vec<_> = rows
        .iter()
        .map(|r| r.finished.as_ref().unwrap().outcome)
        .collect();
    assert_eq!(
        outcomes,
        [
            InboundEmailOutcome::Applied,
            InboundEmailOutcome::AlreadyApplied
        ]
    );
}

/// The process dies after the ledger row is written but before the status
/// update: the re-run finds the row and records `already_applied`; never a
/// second charge.
#[tokio::test(start_paused = true)]
async fn a_crash_after_the_ledger_write_never_charges_twice() {
    let reader = happy_reader();
    let rig = Rig::new(reader.clone());
    rig.inbound.fail_finish.store(1, Ordering::SeqCst);

    rig.deliver("tok-1", "<order-1@example.com>", "Your Amazon.com order")
        .await;
    settle().await;
    assert_eq!(rig.ledger.rows().len(), 1, "the charge was written");
    assert_ne!(rig.inbound.rows()[0].status, InboundEmailStatus::Done);

    tokio::time::sleep(Duration::from_mins(5)).await;
    settle().await;

    let row = &rig.inbound.rows()[0];
    assert_eq!(row.status, InboundEmailStatus::Done);
    assert_eq!(
        row.finished.as_ref().unwrap().outcome,
        InboundEmailOutcome::AlreadyApplied
    );
    assert_eq!(rig.ledger.rows().len(), 1, "still one charge");
}

/// A save that fails for good (a constraint the row breaks) does not retry
/// hourly forever: 6 h after receipt it becomes a review item naming the error,
/// and nothing is scheduled afterwards.
#[tokio::test(start_paused = true)]
async fn a_save_that_always_fails_ends_as_a_review_item_after_six_hours() {
    let reader = happy_reader();
    let rig = Rig::new(reader.clone());
    rig.ledger.fail_save.store(true, Ordering::SeqCst);
    rig.deliver("tok-1", "<order-1@example.com>", "Your Amazon.com order")
        .await;

    tokio::time::sleep(Duration::from_hours(5)).await;
    settle().await;
    assert_ne!(
        rig.inbound.rows()[0].status,
        InboundEmailStatus::Done,
        "still retrying at 5 h"
    );

    tokio::time::sleep(Duration::from_hours(2)).await;
    settle().await;

    let row = rig.inbound.rows()[0].clone();
    assert_eq!(row.status, InboundEmailStatus::Done);
    let finish = row.finished.unwrap();
    assert_eq!(finish.outcome, InboundEmailOutcome::NeedsReview);
    assert_eq!(
        finish.kind,
        budget_domain::inbound_email::InboundEmailKind::Other
    );
    let detail = finish.detail.unwrap();
    assert!(
        detail.contains("ck_transactions_amount"),
        "names the save error: {detail}"
    );
    assert!(detail.contains("Your Amazon.com order"));
    assert!(row.email_text.is_none(), "text cleared");
    assert_eq!(
        rig.inbound.list_open_reviews_len(rig.state.user_id).await,
        1
    );
    assert!(rig.ledger.rows().is_empty());

    // Nothing is scheduled any more: days later no read, no save, no query.
    let (calls, saves, reads) = (
        rig.inbound.calls(),
        rig.ledger.save_calls.load(Ordering::SeqCst),
        reader.calls(),
    );
    tokio::time::sleep(Duration::from_hours(72)).await;
    settle().await;
    assert_eq!(rig.inbound.calls(), calls);
    assert_eq!(rig.ledger.save_calls.load(Ordering::SeqCst), saves);
    assert_eq!(reader.calls(), reads);
}

/// If even the review item cannot be written, the task stops (and logs an
/// error) instead of looping.
#[tokio::test(start_paused = true)]
async fn when_the_review_item_cannot_be_written_the_task_stops() {
    let reader = happy_reader();
    let rig = Rig::new(reader.clone());
    rig.inbound.fail_finish.store(10_000, Ordering::SeqCst);
    rig.deliver("tok-1", "<order-1@example.com>", "Your Amazon.com order")
        .await;

    tokio::time::sleep(Duration::from_hours(7)).await;
    settle().await;
    assert_ne!(rig.inbound.rows()[0].status, InboundEmailStatus::Done);

    let (calls, reads) = (rig.inbound.calls(), reader.calls());
    tokio::time::sleep(Duration::from_hours(72)).await;
    settle().await;
    assert_eq!(rig.inbound.calls(), calls, "no further attempts");
    assert_eq!(reader.calls(), reads);
}

/// What `/pending` shows while an email is saved but not read: nothing before,
/// a line while it waits and retries (with the next try in ET), nothing once
/// it is done.
#[tokio::test(start_paused = true)]
async fn pending_shows_an_email_that_is_saved_but_not_read_yet() {
    use budget_ui::services::amazon_emails::{waiting_dtos, waiting_line};

    let reader = ScriptedReader::always(Err("503 model busy".into()));
    let rig = Rig::new(reader.clone());
    let user = rig.state.user_id;
    let line = || async {
        let rows = rig.inbound.list_unread(user).await.unwrap();
        waiting_line(&waiting_dtos(rows))
    };

    assert_eq!(line().await, None, "nothing has arrived");

    rig.deliver("tok-1", "<order-1@example.com>", "Ordered: a thing")
        .await;
    settle().await;
    // The first read failed: retrying, due 1 minute after 14:22:55 UTC (09:23 ET).
    assert_eq!(
        line().await.unwrap(),
        "1 Amazon email received, waiting to be read: \"Ordered: a thing\" \
         (retrying, next try ~09:23 ET)"
    );

    rig.deliver("tok-2", "<order-2@example.com>", "Ordered: another thing")
        .await;
    settle().await;
    assert!(
        line()
            .await
            .unwrap()
            .starts_with("2 Amazon emails received"),
        "the count when several wait"
    );
}

#[tokio::test(start_paused = true)]
async fn pending_shows_nothing_once_the_email_is_read() {
    use budget_ui::services::amazon_emails::{waiting_dtos, waiting_line};

    let rig = Rig::new(happy_reader());
    rig.deliver("tok-1", "<order-1@example.com>", "Ordered: a thing")
        .await;
    settle().await;

    let rows = rig.inbound.list_unread(rig.state.user_id).await.unwrap();
    assert!(rows.is_empty(), "a done row is not listed");
    assert_eq!(waiting_line(&waiting_dtos(rows)), None);
}
