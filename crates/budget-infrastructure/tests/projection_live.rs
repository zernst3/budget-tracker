//! Live-Postgres test for `AccountSnapshotRepository::latest_day` (the
//! projection's balance input, stage 3).
//!
//! Gated on `DATABASE_URL` like the other live tests (a no-op when unset). It
//! proves the one-statement override returns exactly the rows of the user's
//! most recent snapshot day, scoped to that user, and nothing for a user with
//! no snapshots.
//!
//! ```text
//! DATABASE_URL=postgres://localhost/budget_repo_test \
//!     cargo test -p budget-infrastructure --test projection_live
//! ```

#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

use chrono::{NaiveDate, Utc};
use sea_orm::{Database, DatabaseConnection};

use budget_domain::account_snapshot::{
    AccountSnapshotRepository, AccountValueBasis, AccountValueSnapshot,
};
use budget_domain::ids::{AccountValueSnapshotId, UserId};
use budget_domain::money::Money;
use budget_domain::repositories::UserRepository;
use budget_domain::user::User;
use budget_domain::validated::Email;
use budget_infrastructure::{PostgresAccountSnapshotRepository, PostgresUserRepository};
use budget_migration::{Migrator, MigratorTrait};

async fn connect(url: &str) -> DatabaseConnection {
    Database::connect(url)
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"))
}

fn snapshot(user_id: UserId, label: &str, day: NaiveDate, dollars: i64) -> AccountValueSnapshot {
    AccountValueSnapshot {
        id: AccountValueSnapshotId::generate(),
        user_id,
        account_id: None,
        account_label: label.to_owned(),
        snapshot_date: day,
        value: Money::from_major(dollars),
        value_basis: AccountValueBasis::Reported,
        captured_at: Utc::now(),
    }
}

async fn user(url: &str, email: &str) -> UserId {
    let id = UserId::generate();
    PostgresUserRepository::new(connect(url).await)
        .save(
            &User {
                id,
                email: Email::try_new(email).unwrap(),
                password_hash: "x".to_owned(),
                totp_secret: None,
                tracking_start_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
                created_at: Utc::now(),
            },
            None,
        )
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn latest_day_returns_the_most_recent_day_for_that_user_only() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL unset: skipping the live latest_day test");
        return;
    };
    let db = connect(&url).await;
    Migrator::fresh(&db)
        .await
        .unwrap_or_else(|e| panic!("fresh: {e}"));

    let a = user(&url, "projection-a@example.test").await;
    let b = user(&url, "projection-b@example.test").await;
    let empty = user(&url, "projection-c@example.test").await;
    let d = |day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap();

    let repo = PostgresAccountSnapshotRepository::new(connect(&url).await);
    let rows = vec![
        snapshot(a, "Brokerage", d(1), 1_000),
        snapshot(a, "Closed account", d(1), 5_000),
        snapshot(a, "Brokerage", d(8), 2_000),
        snapshot(a, "Workplace Plan", d(8), 3_000),
        snapshot(a, "Brokerage", d(5), 1_500),
        // A later day for ANOTHER user must not move user a's "latest".
        snapshot(b, "Brokerage", d(9), 9_000),
    ];
    assert_eq!(repo.insert_missing(&rows).await.unwrap(), 6);

    let latest = repo.latest_day(a).await.unwrap();
    let got: Vec<(&str, NaiveDate, Money)> = latest
        .iter()
        .map(|s| (s.account_label.as_str(), s.snapshot_date, s.value))
        .collect();
    assert_eq!(
        got,
        vec![
            ("Brokerage", d(8), Money::from_major(2_000)),
            ("Workplace Plan", d(8), Money::from_major(3_000)),
        ],
        "only user a's most recent day, sorted by label"
    );
    assert!(latest.iter().all(|s| s.user_id == a));

    let latest_b = repo.latest_day(b).await.unwrap();
    assert_eq!(latest_b.len(), 1);
    assert_eq!(latest_b[0].snapshot_date, d(9));

    assert!(repo.latest_day(empty).await.unwrap().is_empty());
}
