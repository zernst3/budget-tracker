//! Live-Postgres checks for the goals-based review schema (m0022–m0024).
//!
//! Gated on `GOALS_SCHEMA_DATABASE_URL`, a database this test may wipe: when
//! unset the test is a no-op, so the suite stays green without a database. It
//! uses its own variable rather than `DATABASE_URL` because it drops every
//! table, and the genesis test in this crate already claims that one.
//!
//! 1. Apply up to m0021 only (the schema production had before this change)
//!    and write a user and an account there, as existing data.
//! 2. Apply the rest: m0022–m0024 must apply on top of populated m0021 tables.
//! 3. Check the new constraints with real rows: one goals row per user, the
//!    range checks, one profile per account and its FK to `accounts`, one
//!    snapshot per account label per day, `ON DELETE SET NULL` on snapshots.
//! 4. Roll the three back and re-apply them (reversible and idempotent,
//!    `PROC-CI-MIGRATION-HYGIENE-1`).
//!
//! ```text
//! GOALS_SCHEMA_DATABASE_URL=postgres://localhost/goals_schema_test \
//!     cargo test -p budget-migration --test goals_review_schema
//! ```

// Test-only: panicking is the failure signal here; the workspace denies
// `panic` in production code and this integration target is exempt by intent.
#![allow(clippy::panic)]

use budget_migration::{Migrator, MigratorTrait};
use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};

/// Migrations up to and including m0021, the last one before this change.
const MIGRATIONS_BEFORE_GOALS: u32 = 21;

const USER_ID: &str = "00000000-0000-4000-8000-000000000001";
const ACCOUNT_ID: &str = "00000000-0000-4000-8000-0000000000a1";

async fn exec(db: &DatabaseConnection, sql: &str) -> Result<(), sea_orm::DbErr> {
    db.execute(Statement::from_string(DbBackend::Postgres, sql.to_owned()))
        .await
        .map(|_| ())
}

async fn must(db: &DatabaseConnection, sql: &str) {
    exec(db, sql)
        .await
        .unwrap_or_else(|e| panic!("expected success: {sql}\n{e}"));
}

async fn must_fail(db: &DatabaseConnection, sql: &str, why: &str) {
    assert!(
        exec(db, sql).await.is_err(),
        "expected a constraint violation ({why}): {sql}"
    );
}

async fn table_exists(db: &DatabaseConnection, table: &str) -> bool {
    let row = db
        .query_one(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT to_regclass($1) IS NOT NULL AS present",
            vec![format!("public.{table}").into()],
        ))
        .await
        .unwrap_or_else(|e| panic!("to_regclass({table}): {e}"))
        .unwrap_or_else(|| panic!("to_regclass({table}) returned no row"));
    row.try_get::<bool>("", "present")
        .unwrap_or_else(|e| panic!("read present: {e}"))
}

async fn count(db: &DatabaseConnection, sql: &str) -> i64 {
    let row = db
        .query_one(Statement::from_string(DbBackend::Postgres, sql.to_owned()))
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .unwrap_or_else(|| panic!("{sql}: no row"));
    row.try_get::<i64>("", "n")
        .unwrap_or_else(|e| panic!("read n: {e}"))
}

async fn seed_existing_data(db: &DatabaseConnection) {
    must(
        db,
        &format!(
            "INSERT INTO users (id, email, password_hash, tracking_start_date, created_at) \
             VALUES ('{USER_ID}', 'schema-test@example.test', 'x', '2026-01-01', now())"
        ),
    )
    .await;
    must(
        db,
        &format!(
            "INSERT INTO accounts (id, user_id, name, type) \
             VALUES ('{ACCOUNT_ID}', '{USER_ID}', 'Example Brokerage ••••1234', 'investment')"
        ),
    )
    .await;
}

async fn check_goals_table(db: &DatabaseConnection) {
    // Every field optional: a row with nothing but the key and timestamps.
    must(
        db,
        &format!(
            "INSERT INTO retirement_goals (user_id, created_at, updated_at) \
             VALUES ('{USER_ID}', now(), now())"
        ),
    )
    .await;
    must_fail(
        db,
        &format!(
            "INSERT INTO retirement_goals (user_id, created_at, updated_at) \
             VALUES ('{USER_ID}', now(), now())"
        ),
        "one goals row per user",
    )
    .await;
    must(
        db,
        "UPDATE retirement_goals SET withdrawal_rate_low_pct = 5, \
         withdrawal_rate_high_pct = 6, retirement_age_low = 50, retirement_age_high = 55",
    )
    .await;
    must_fail(
        db,
        "UPDATE retirement_goals SET withdrawal_rate_low_pct = 7",
        "withdrawal range low <= high",
    )
    .await;
    must_fail(
        db,
        "UPDATE retirement_goals SET retirement_age_high = 49",
        "age range low <= high",
    )
    .await;
}

async fn check_profiles_table(db: &DatabaseConnection) {
    must(
        db,
        &format!(
            "INSERT INTO investment_account_profiles \
             (id, user_id, account_id, kind, access_age, rule_of_55_eligible, created_at, updated_at) \
             VALUES (gen_random_uuid(), '{USER_ID}', '{ACCOUNT_ID}', 'traditional_401k', 59.5, true, now(), now())"
        ),
    )
    .await;
    must_fail(
        db,
        &format!(
            "INSERT INTO investment_account_profiles (id, user_id, account_id, created_at, updated_at) \
             VALUES (gen_random_uuid(), '{USER_ID}', '{ACCOUNT_ID}', now(), now())"
        ),
        "one profile per account",
    )
    .await;
    must_fail(
        db,
        &format!(
            "INSERT INTO investment_account_profiles (id, user_id, account_id, created_at, updated_at) \
             VALUES (gen_random_uuid(), '{USER_ID}', gen_random_uuid(), now(), now())"
        ),
        "account_id is a real FK to accounts",
    )
    .await;
}

async fn check_snapshots_table(db: &DatabaseConnection) {
    let insert = |label: &str, date: &str| {
        format!(
            "INSERT INTO account_value_snapshots \
             (id, user_id, account_id, account_label, snapshot_date, value, value_basis, captured_at) \
             VALUES (gen_random_uuid(), '{USER_ID}', '{ACCOUNT_ID}', '{label}', '{date}', 1234.56, 'reported', now())"
        )
    };
    must(db, &insert("Example Brokerage ••••1234", "2026-12-10")).await;
    must(db, &insert("Example Brokerage ••••1234", "2026-12-11")).await;
    must_fail(
        db,
        &insert("Example Brokerage ••••1234", "2026-12-10"),
        "one snapshot per account per day",
    )
    .await;

    // Deleting the account keeps its history, unlinked; the profile goes.
    must(
        db,
        &format!("DELETE FROM accounts WHERE id = '{ACCOUNT_ID}'"),
    )
    .await;
    assert_eq!(
        count(
            db,
            "SELECT count(*) AS n FROM account_value_snapshots WHERE account_id IS NULL"
        )
        .await,
        2,
        "snapshots survive the account, with account_id set to NULL"
    );
    assert_eq!(
        count(db, "SELECT count(*) AS n FROM investment_account_profiles").await,
        0,
        "a profile is deleted with its account"
    );
}

#[tokio::test]
async fn goals_schema_applies_on_top_of_m0021_and_rolls_back() {
    let Ok(url) = std::env::var("GOALS_SCHEMA_DATABASE_URL") else {
        eprintln!("GOALS_SCHEMA_DATABASE_URL unset: skipping the live goals-schema test");
        return;
    };
    let db = Database::connect(&url)
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));

    // Start from an empty database, then stop at m0021.
    Migrator::fresh(&db)
        .await
        .unwrap_or_else(|e| panic!("fresh: {e}"));
    Migrator::down(&db, None)
        .await
        .unwrap_or_else(|e| panic!("down to empty: {e}"));
    Migrator::up(&db, Some(MIGRATIONS_BEFORE_GOALS))
        .await
        .unwrap_or_else(|e| panic!("up to m0021: {e}"));
    assert!(!table_exists(&db, "retirement_goals").await);
    seed_existing_data(&db).await;

    // m0022–m0024 on top of the populated m0021 schema.
    Migrator::up(&db, None)
        .await
        .unwrap_or_else(|e| panic!("up from m0021: {e}"));
    for table in [
        "retirement_goals",
        "investment_account_profiles",
        "account_value_snapshots",
    ] {
        assert!(table_exists(&db, table).await, "{table} was not created");
    }
    check_goals_table(&db).await;
    check_profiles_table(&db).await;
    check_snapshots_table(&db).await;

    // Reversible: everything after m0021 (m0022-m0024, plus any later
    // migration such as m0025) rolls back cleanly, leaving m0021's tables.
    let after_m0021 = u32::try_from(Migrator::migrations().len())
        .unwrap_or_else(|e| panic!("migration count: {e}"))
        - MIGRATIONS_BEFORE_GOALS;
    Migrator::down(&db, Some(after_m0021))
        .await
        .unwrap_or_else(|e| panic!("down the goals migrations: {e}"));
    assert!(!table_exists(&db, "retirement_goals").await);
    assert!(!table_exists(&db, "investment_account_profiles").await);
    assert!(!table_exists(&db, "account_value_snapshots").await);
    assert!(table_exists(&db, "accounts").await);

    // Re-apply, then apply again: the second run is a no-op.
    Migrator::up(&db, None)
        .await
        .unwrap_or_else(|e| panic!("re-apply: {e}"));
    Migrator::up(&db, None)
        .await
        .unwrap_or_else(|e| panic!("idempotent up: {e}"));
    assert!(table_exists(&db, "account_value_snapshots").await);
}
