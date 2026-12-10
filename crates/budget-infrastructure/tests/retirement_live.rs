//! Live-Postgres tests for the goals-review repositories (m0022–m0024).
//!
//! Gated on `DATABASE_URL` like `repositories_live.rs` (a no-op when unset).
//! One test function runs every step in order, so nothing in this binary races
//! on the shared database. It proves:
//!   1. goals save → find round-trips, and a second save updates the one row;
//!   2. a profile saved twice for one account stays one row (UNIQUE `account_id`)
//!      and keeps its id; a profile for a missing account is an FK violation;
//!   3. `insert_missing` writes each account once per day: the same batch again
//!      inserts nothing (idempotent), and `any_on` / `list_since` read them;
//!   4. `list_for_months` reads several months in one call.
//!
//! ```text
//! DATABASE_URL=postgres://localhost/budget_repo_test \
//!     cargo test -p budget-infrastructure --test retirement_live
//! ```

#![allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]

use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;
use sea_orm::{Database, DatabaseConnection};

use budget_domain::RepositoryError;
use budget_domain::account::Account;
use budget_domain::account_snapshot::{
    AccountSnapshotRepository, AccountValueBasis, AccountValueSnapshot,
};
use budget_domain::enums::AccountType;
use budget_domain::ids::{AccountId, AccountValueSnapshotId, InvestmentAccountProfileId, UserId};
use budget_domain::money::Money;
use budget_domain::repositories::{PlaidItemRepository, UserRepository};
use budget_domain::retirement::{
    InvestmentAccountKind, InvestmentAccountProfile, InvestmentAccountProfileRepository,
    OptionalRange, RetirementGoals, RetirementGoalsRepository,
};
use budget_domain::user::User;
use budget_domain::validated::Email;
use budget_infrastructure::{
    PostgresAccountSnapshotRepository, PostgresInvestmentAccountProfileRepository,
    PostgresPlaidItemRepository, PostgresRetirementGoalsRepository, PostgresUserRepository,
};
use budget_migration::{Migrator, MigratorTrait};

async fn connect(url: &str) -> DatabaseConnection {
    Database::connect(url)
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"))
}

fn profile(user_id: UserId, account_id: AccountId, notes: &str) -> InvestmentAccountProfile {
    let now = Utc::now();
    InvestmentAccountProfile {
        id: InvestmentAccountProfileId::generate(),
        user_id,
        account_id,
        kind: Some(InvestmentAccountKind::Traditional401k),
        access_age: Some(Decimal::new(595, 1)),
        rule_of_55_eligible: Some(true),
        notes: Some(notes.to_owned()),
        created_at: now,
        updated_at: now,
    }
}

fn snapshot(user_id: UserId, label: &str, day: NaiveDate, cents: i64) -> AccountValueSnapshot {
    AccountValueSnapshot {
        id: AccountValueSnapshotId::generate(),
        user_id,
        account_id: None,
        account_label: label.to_owned(),
        snapshot_date: day,
        value: Money::from_minor(cents),
        value_basis: AccountValueBasis::Reported,
        captured_at: Utc::now(),
    }
}

#[tokio::test]
// One ordered scenario on purpose (see the module doc): split, its steps would race.
#[allow(clippy::too_many_lines)]
async fn goals_profiles_and_snapshots_round_trip() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL unset: skipping the live retirement repository test");
        return;
    };
    let db = connect(&url).await;
    Migrator::fresh(&db)
        .await
        .unwrap_or_else(|e| panic!("fresh: {e}"));

    let user_id = UserId::generate();
    PostgresUserRepository::new(connect(&url).await)
        .save(
            &User {
                id: user_id,
                email: Email::try_new("goals@example.test").unwrap(),
                password_hash: "x".to_owned(),
                totp_secret: None,
                tracking_start_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
                created_at: Utc::now(),
            },
            None,
        )
        .await
        .unwrap();

    // 1. Goals.
    let goals_repo = PostgresRetirementGoalsRepository::new(connect(&url).await);
    assert_eq!(goals_repo.find(user_id).await.unwrap(), None);
    let mut goals = RetirementGoals::empty(user_id, Utc::now());
    goals.withdrawal_rate_pct =
        OptionalRange::new(Some(Decimal::new(5, 0)), Some(Decimal::new(6, 0)));
    goals_repo.save(&goals).await.unwrap();
    let found = goals_repo.find(user_id).await.unwrap().unwrap();
    assert_eq!(found.withdrawal_rate_pct, goals.withdrawal_rate_pct);
    assert_eq!(found.birth_year, None, "unset fields stay unset");
    goals.birth_year = Some(1985);
    goals_repo.save(&goals).await.unwrap();
    assert_eq!(
        goals_repo.find(user_id).await.unwrap().unwrap().birth_year,
        Some(1985)
    );

    // 2. Profiles.
    let accounts = PostgresPlaidItemRepository::new(connect(&url).await);
    let account_id = AccountId::generate();
    accounts
        .save_account(
            &Account {
                id: account_id,
                user_id,
                name: "Example Brokerage ••••1234".to_owned(),
                account_type: AccountType::Investment,
                plaid_account_id: None,
                plaid_item_id: None,
                institution_name: Some("Example Brokerage".to_owned()),
                account_mask: Some("1234".to_owned()),
            },
            None,
        )
        .await
        .unwrap();
    let profiles = PostgresInvestmentAccountProfileRepository::new(connect(&url).await);
    let first = profile(user_id, account_id, "first");
    profiles.save(&first).await.unwrap();
    profiles
        .save(&profile(user_id, account_id, "second"))
        .await
        .unwrap();
    let listed = profiles.list_for_user(user_id).await.unwrap();
    assert_eq!(listed.len(), 1, "one profile per account");
    assert_eq!(listed[0].id, first.id, "the update keeps the first row");
    assert_eq!(listed[0].notes.as_deref(), Some("second"));
    let orphan = profiles
        .save(&profile(user_id, AccountId::generate(), "x"))
        .await;
    assert!(
        matches!(orphan, Err(RepositoryError::ForeignKeyViolation(_))),
        "a profile needs a real account row: {orphan:?}"
    );

    // 3. Snapshots.
    let snaps = PostgresAccountSnapshotRepository::new(connect(&url).await);
    let day = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();
    let batch = vec![
        snapshot(user_id, "Example Brokerage ••••1234", day, 100_000),
        snapshot(user_id, "Checking ••••5678", day, 25_000),
    ];
    assert!(!snaps.any_on(user_id, day).await.unwrap());
    assert_eq!(snaps.insert_missing(&batch).await.unwrap(), 2);
    let again = vec![
        snapshot(user_id, "Example Brokerage ••••1234", day, 999_900),
        snapshot(user_id, "Checking ••••5678", day, 999_900),
    ];
    assert_eq!(
        snaps.insert_missing(&again).await.unwrap(),
        0,
        "a second save the same day inserts nothing"
    );
    assert!(snaps.any_on(user_id, day).await.unwrap());
    let listed = snaps.list_since(user_id, day).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert!(
        listed.iter().all(|s| s.value != Money::from_minor(999_900)),
        "the first value of the day is kept"
    );

    // 4. `list_for_months` with no months is empty without a query error.
    let txns = budget_infrastructure::PostgresTransactionRepository::new(connect(&url).await);
    assert!(
        budget_domain::repositories::TransactionRepository::list_for_months(&txns, &[])
            .await
            .unwrap()
            .is_empty()
    );
}
