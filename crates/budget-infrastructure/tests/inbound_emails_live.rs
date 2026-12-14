//! Live-Postgres proof of the saved-then-read email flow (m0027,
//! `docs/AMAZON_EMAIL_INGEST.md`): the migration keeps old rows valid, the
//! unique indexes answer duplicates, the claim is atomic, finishing clears the
//! email text, and the database itself refuses an inconsistent row.
//!
//! Gated on `DATABASE_URL` (a no-op without it), like `repositories_live.rs`:
//!
//! ```text
//! DATABASE_URL=postgres://localhost/budget_inbound_test cargo test -p budget-infrastructure --test inbound_emails_live
//! ```
//!
//! One test function on purpose: it resets the schema first, so it must not
//! run in parallel with another test that does the same.
#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use sea_orm::{ConnectionTrait, Database, DatabaseBackend, DatabaseConnection, Statement};
use uuid::Uuid;

use budget_domain::ids::{InboundEmailId, TransactionId, UserId};
use budget_domain::inbound_email::{
    EmailFinish, InboundEmailKind, InboundEmailOutcome, InboundEmailRepository, InsertReceived,
    NewInboundEmail,
};
use budget_domain::money::Money;
use budget_infrastructure::PostgresInboundEmailRepository;
use budget_migration::{Migrator, MigratorTrait};

async fn connect(url: &str) -> DatabaseConnection {
    Database::connect(url)
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"))
}

async fn exec(
    db: &DatabaseConnection,
    sql: &str,
    values: Vec<sea_orm::Value>,
) -> Result<(), String> {
    db.execute(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        sql,
        values,
    ))
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 14, 14, 22, 55).unwrap()
}

fn new_email(user_id: UserId, n: u32) -> NewInboundEmail {
    NewInboundEmail {
        id: InboundEmailId::generate(),
        user_id,
        message_id: format!("<order-{n}@example.com>"),
        mailgun_token: format!("token-{n}"),
        received_at: t0(),
        sender: "owner@example.com".into(),
        subject: "Your Amazon.com order".into(),
        from_address: "auto-confirm@amazon.com".into(),
        email_text: "Order Total: $20.00".into(),
        email_date: NaiveDate::from_ymd_opt(2026, 12, 14).unwrap(),
    }
}

fn applied() -> EmailFinish {
    EmailFinish {
        kind: InboundEmailKind::Order,
        outcome: InboundEmailOutcome::Applied,
        order_number: Some("123-1234567-1234567".into()),
        transaction_id: None,
        detail: None,
        suggested_amount: None,
    }
}

// One sequential scenario against one database (the sections share the same rows
// and it resets the schema first), so it stays a single function.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn the_saved_then_read_flow_holds_against_real_postgres() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        return;
    };
    let db = connect(&url).await;
    Migrator::fresh(&db).await.expect("fresh schema");

    let user = Uuid::new_v4();
    exec(
        &db,
        "INSERT INTO users (id, email, password_hash, tracking_start_date, created_at) \
         VALUES ($1, 'owner@example.com', 'x', DATE '2026-11-01', now())",
        vec![user.into()],
    )
    .await
    .unwrap();
    let user_id = UserId::new(user);

    // --- m0027 + m0028 keep an existing (pre-migration) row valid, and re-run. ---
    Migrator::down(&db, Some(2))
        .await
        .expect("m0027+m0028 down");
    exec(
        &db,
        "INSERT INTO inbound_emails (id, user_id, message_id, mailgun_token, received_at, \
         sender, subject, kind, outcome) VALUES ($1, $2, '<old@example.com>', 'old-token', \
         now(), 'owner@example.com', 'Old order', 'order', 'applied')",
        vec![Uuid::new_v4().into(), user.into()],
    )
    .await
    .unwrap();
    Migrator::up(&db, None)
        .await
        .expect("m0027+m0028 up over existing rows");
    let old_row = db
        .query_one(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT status, attempts, kind::text AS kind, outcome::text AS outcome, \
             email_text, suggested_amount FROM inbound_emails WHERE message_id = '<old@example.com>'",
        ))
        .await
        .unwrap()
        .expect("the old row survived");
    assert_eq!(old_row.try_get::<String>("", "status").unwrap(), "done");
    assert_eq!(old_row.try_get::<i32>("", "attempts").unwrap(), 0);
    assert_eq!(old_row.try_get::<String>("", "kind").unwrap(), "order");
    assert_eq!(old_row.try_get::<String>("", "outcome").unwrap(), "applied");
    assert!(
        old_row
            .try_get::<Option<String>>("", "email_text")
            .unwrap()
            .is_none()
    );
    assert!(
        old_row
            .try_get::<Option<rust_decimal::Decimal>>("", "suggested_amount")
            .unwrap()
            .is_none()
    );
    // Down then up again, over the same data: idempotent in both directions.
    Migrator::down(&db, Some(2))
        .await
        .expect("m0027+m0028 down again");
    Migrator::up(&db, None).await.expect("m0027+m0028 up again");

    // Rebuild a known state for the rest.
    Migrator::fresh(&db).await.expect("fresh schema");
    exec(
        &db,
        "INSERT INTO users (id, email, password_hash, tracking_start_date, created_at) \
         VALUES ($1, 'owner@example.com', 'x', DATE '2026-11-01', now())",
        vec![user.into()],
    )
    .await
    .unwrap();
    let repo = PostgresInboundEmailRepository::new(connect(&url).await);

    // --- Duplicates are answers, not errors. ---
    let first = new_email(user_id, 1);
    assert_eq!(
        repo.insert_received(&first).await.unwrap(),
        InsertReceived::Inserted
    );
    let again = NewInboundEmail {
        id: InboundEmailId::generate(),
        mailgun_token: "token-new".into(),
        ..first.clone()
    };
    assert_eq!(
        repo.insert_received(&again).await.unwrap(),
        InsertReceived::DuplicateMessage
    );
    let same_token_same_message = NewInboundEmail {
        id: InboundEmailId::generate(),
        ..first.clone()
    };
    assert_eq!(
        repo.insert_received(&same_token_same_message)
            .await
            .unwrap(),
        InsertReceived::DuplicateMessage,
        "an identical redelivery is a duplicate message, whichever index fires first"
    );
    let replay = NewInboundEmail {
        id: InboundEmailId::generate(),
        message_id: "<other@example.com>".into(),
        ..first.clone()
    };
    assert_eq!(
        repo.insert_received(&replay).await.unwrap(),
        InsertReceived::DuplicateToken
    );

    // --- The claim is atomic: of many racing claims exactly one wins. ---
    for n in 10..30 {
        let row = new_email(user_id, n);
        repo.insert_received(&row).await.unwrap();
        let (a, b, c) = (
            PostgresInboundEmailRepository::new(connect(&url).await),
            PostgresInboundEmailRepository::new(connect(&url).await),
            PostgresInboundEmailRepository::new(connect(&url).await),
        );
        let lease = Duration::minutes(5);
        let (ra, rb, rc) = tokio::join!(
            a.claim(row.id, t0(), lease),
            b.claim(row.id, t0(), lease),
            c.claim(row.id, t0(), lease)
        );
        let winners = [ra.unwrap(), rb.unwrap(), rc.unwrap()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        assert_eq!(winners.len(), 1, "exactly one claim wins (row {n})");
        assert_eq!(winners[0].attempts, 1);
        assert_eq!(winners[0].email_text, "Order Total: $20.00");
    }

    // --- A live claim blocks; an expired one can be taken over. ---
    let row = new_email(user_id, 40);
    repo.insert_received(&row).await.unwrap();
    assert!(
        repo.claim(row.id, t0(), Duration::minutes(5))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        repo.claim(row.id, t0() + Duration::minutes(4), Duration::minutes(5))
            .await
            .unwrap()
            .is_none()
    );
    let taken = repo
        .claim(row.id, t0() + Duration::minutes(6), Duration::minutes(5))
        .await
        .unwrap()
        .expect("the expired claim is taken over");
    assert_eq!(taken.attempts, 2);

    // --- Release puts it back as `received`, due later; it can be claimed again. ---
    repo.release_for_retry(row.id, t0() + Duration::minutes(8), "503 model busy")
        .await
        .unwrap();
    let unfinished = repo.list_unfinished().await.unwrap();
    let mine = unfinished.iter().find(|u| u.id == row.id).unwrap();
    assert_eq!(mine.next_attempt_at, Some(t0() + Duration::minutes(8)));
    assert!(
        repo.claim(row.id, t0() + Duration::minutes(9), Duration::minutes(5))
            .await
            .unwrap()
            .is_some()
    );

    // --- /pending's light list: not-done rows only, summary columns only. ---
    let unread = repo.list_unread(user_id).await.unwrap();
    assert!(
        unread.iter().any(|u| u.id == first.id),
        "a received row is listed"
    );
    let reading = unread
        .iter()
        .find(|u| u.id == row.id)
        .expect("a reading row is listed");
    assert_eq!(reading.attempts, 3);
    assert_eq!(reading.subject, "Your Amazon.com order");
    let stranger = UserId::new(Uuid::new_v4());
    assert!(
        repo.list_unread(stranger).await.unwrap().is_empty(),
        "scoped to the user"
    );

    // --- Finishing clears the text; the row leaves the sweep; a second finish does nothing. ---
    repo.finish(row.id, &applied()).await.unwrap();
    assert!(
        repo.list_unread(user_id)
            .await
            .unwrap()
            .iter()
            .all(|u| u.id != row.id),
        "done rows are not listed"
    );
    assert!(
        repo.list_unfinished()
            .await
            .unwrap()
            .iter()
            .all(|u| u.id != row.id)
    );
    let done = repo
        .find(user_id, row.id)
        .await
        .unwrap()
        .expect("a done row is a record");
    assert_eq!(done.outcome, InboundEmailOutcome::Applied);
    assert!(
        repo.claim(row.id, t0() + Duration::hours(1), Duration::minutes(5))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo.message_recorded(user_id, &row.message_id)
            .await
            .unwrap()
    );
    let text_left: i64 = {
        let r = db
            .query_one(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT count(*) AS n FROM inbound_emails WHERE id = $1 AND (email_text IS NOT NULL OR from_address IS NOT NULL)",
                vec![row.id.value().into()],
            ))
            .await
            .unwrap()
            .unwrap();
        r.try_get("", "n").unwrap()
    };
    assert_eq!(text_left, 0, "a finished row holds no email text");

    // --- A needs_review row shows on /pending until marked reviewed. ---
    let review = new_email(user_id, 50);
    repo.insert_received(&review).await.unwrap();
    repo.claim(review.id, t0(), Duration::minutes(5))
        .await
        .unwrap()
        .unwrap();
    repo.finish(
        review.id,
        &EmailFinish {
            kind: InboundEmailKind::Other,
            outcome: InboundEmailOutcome::NeedsReview,
            order_number: None,
            transaction_id: None,
            detail: Some("could not be read after hours of retries".into()),
            suggested_amount: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(repo.list_open_reviews(user_id).await.unwrap().len(), 1);
    repo.mark_reviewed(user_id, review.id, t0()).await.unwrap();
    assert!(repo.list_open_reviews(user_id).await.unwrap().is_empty());

    // --- m0028: suggested_amount roundtrip and resolve_review atomicity. ---
    let order_rev = new_email(user_id, 55);
    repo.insert_received(&order_rev).await.unwrap();
    repo.claim(order_rev.id, t0(), Duration::minutes(5))
        .await
        .unwrap()
        .unwrap();
    repo.finish(
        order_rev.id,
        &EmailFinish {
            kind: InboundEmailKind::Order,
            outcome: InboundEmailOutcome::NeedsReview,
            order_number: Some("114-1234567-7654321".into()),
            transaction_id: None,
            detail: Some("amount not written in email".into()),
            suggested_amount: Some(Money::from_minor(4_820)),
        },
    )
    .await
    .unwrap();
    let loaded = repo.find(user_id, order_rev.id).await.unwrap().unwrap();
    assert_eq!(loaded.suggested_amount, Some(Money::from_minor(4_820)));
    assert_eq!(loaded.email_date, Some(order_rev.email_date));
    // Insert a real budget + month + transaction row so the FK on transaction_id holds.
    let budget_id = Uuid::new_v4();
    let month_id = Uuid::new_v4();
    let txn_id = Uuid::new_v4();
    exec(
        &db,
        "INSERT INTO budgets (id, user_id, name, effective_from, created_at) \
         VALUES ($1, $2, 'Main', DATE '2026-11-01', now())",
        vec![budget_id.into(), user.into()],
    )
    .await
    .unwrap();
    exec(
        &db,
        "INSERT INTO months (id, user_id, budget_id, year, month, status, opened_at) \
         VALUES ($1, $2, $3, 2026, 12, 'open', now())",
        vec![month_id.into(), user.into(), budget_id.into()],
    )
    .await
    .unwrap();
    exec(
        &db,
        "INSERT INTO transactions (id, user_id, month_id, date, amount, description, \
         status, source, plaid_transaction_id, created_at, updated_at) \
         VALUES ($1, $2, $3, DATE '2026-12-14', -48.20, 'Amazon order 114-1234567-7654321', \
         'settled', 'manual', 'amazon:114-1234567-7654321', now(), now())",
        vec![txn_id.into(), user.into(), month_id.into()],
    )
    .await
    .unwrap();
    assert!(
        repo.resolve_review(
            user_id,
            order_rev.id,
            InboundEmailOutcome::Applied,
            TransactionId::new(txn_id),
            t0()
        )
        .await
        .unwrap()
    );
    // Second resolve_review on the same row is a no-op (returns false).
    assert!(
        !repo
            .resolve_review(
                user_id,
                order_rev.id,
                InboundEmailOutcome::Applied,
                TransactionId::new(txn_id),
                t0()
            )
            .await
            .unwrap()
    );
    let resolved = repo.find(user_id, order_rev.id).await.unwrap().unwrap();
    assert_eq!(resolved.outcome, InboundEmailOutcome::Applied);
    assert_eq!(resolved.transaction_id, Some(TransactionId::new(txn_id)));
    assert!(resolved.reviewed_at.is_some());

    // --- The database refuses an inconsistent row, whatever the code does. ---
    let id = new_email(user_id, 60);
    repo.insert_received(&id).await.unwrap();
    let done_without_outcome = exec(
        &db,
        "UPDATE inbound_emails SET status = 'done', email_text = NULL, from_address = NULL WHERE id = $1",
        vec![id.id.value().into()],
    )
    .await;
    assert!(
        done_without_outcome
            .unwrap_err()
            .contains("ck_inbound_emails_done_has_outcome")
    );
    let done_keeping_text = exec(
        &db,
        "UPDATE inbound_emails SET status = 'done', kind = 'order', outcome = 'applied' WHERE id = $1",
        vec![id.id.value().into()],
    )
    .await;
    assert!(
        done_keeping_text
            .unwrap_err()
            .contains("ck_inbound_emails_done_no_body")
    );
    let bad_status = exec(
        &db,
        "UPDATE inbound_emails SET status = 'stuck' WHERE id = $1",
        vec![id.id.value().into()],
    )
    .await;
    assert!(bad_status.unwrap_err().contains("ck_inbound_emails_status"));
}
