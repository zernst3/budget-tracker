//! Live checks for the spreadsheet backup against a real Postgres, gated on
//! `DATABASE_URL` (a no-op without it, like `tests/repositories_live.rs`).
//!
//! Unlike `repositories_live.rs` these tests do NOT reset the schema: they apply
//! pending migrations, insert their own rows under fresh ids, and delete them
//! again, so they are safe to run against a local development database.
//!
//! ```text
//! DATABASE_URL=postgres://... cargo test -p budget-infrastructure --lib data_export
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};

use sea_orm::{ConnectionTrait, Database, DatabaseBackend, DatabaseConnection, Statement};
use uuid::Uuid;

use budget_domain::data_export::{DataExportRepository, ExportCell};
use budget_domain::ids::UserId;

use super::PostgresDataExportRepository;
use super::tables::{EXCLUDED_COLUMNS, EXCLUDED_TABLES, EXPORTED_TABLES};
use crate::run_pending_migrations;

/// Connect and bring the schema (including the session store's own table) up
/// to date, or `None` when `DATABASE_URL` is unset.
async fn connect() -> Option<DatabaseConnection> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let db = Database::connect(&url)
        .await
        .expect("connect to DATABASE_URL");
    run_pending_migrations(&db).await.expect("apply migrations");
    crate::auth::session::build_migrated_store(db.get_postgres_connection_pool().clone())
        .await
        .expect("migrate the session store");
    Some(db)
}

/// `schema.table` (just `table` in `public`) -> its column names, for every
/// table outside Postgres's own schemas.
async fn live_columns(db: &DatabaseConnection) -> BTreeMap<String, BTreeSet<String>> {
    let rows = db
        .query_all(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT c.table_schema, c.table_name, c.column_name \
             FROM information_schema.columns c \
             JOIN information_schema.tables t \
               ON t.table_schema = c.table_schema AND t.table_name = c.table_name \
             WHERE t.table_type = 'BASE TABLE' \
               AND c.table_schema NOT IN ('pg_catalog', 'information_schema') \
               AND c.table_schema NOT LIKE 'pg_toast%'",
        ))
        .await
        .expect("read information_schema");
    let mut tables: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in rows {
        let schema: String = row.try_get("", "table_schema").unwrap();
        let table: String = row.try_get("", "table_name").unwrap();
        let column: String = row.try_get("", "column_name").unwrap();
        let key = if schema == "public" {
            table
        } else {
            format!("{schema}.{table}")
        };
        tables.entry(key).or_default().insert(column);
    }
    tables
}

/// Every live table is exported or excluded, and every column of an exported
/// table is exported or excluded: a new table or column fails here until
/// someone decides.
#[tokio::test]
async fn live_schema_is_fully_classified() {
    let Some(db) = connect().await else { return };
    let live = live_columns(&db).await;
    assert!(live.contains_key("users"), "schema not migrated: {live:?}");

    let excluded: BTreeSet<&str> = EXCLUDED_TABLES.iter().map(|(t, _)| *t).collect();
    for (table, columns) in &live {
        if excluded.contains(table.as_str()) {
            continue;
        }
        let spec = EXPORTED_TABLES.iter().find(|t| t.name == table);
        assert!(
            spec.is_some(),
            "live table `{table}` is neither exported nor excluded"
        );
        let Some(spec) = spec else { continue };
        for column in columns {
            let exported = spec.columns.iter().any(|c| c.name == column);
            let dropped = EXCLUDED_COLUMNS
                .iter()
                .any(|(t, c, _)| *t == table && *c == column);
            assert!(
                exported || dropped,
                "live column `{table}.{column}` is neither exported nor excluded"
            );
        }
        for listed in spec.columns {
            assert!(
                columns.contains(listed.name),
                "`{table}.{}` is exported but does not exist",
                listed.name
            );
        }
    }
    for table in EXPORTED_TABLES {
        assert!(
            live.contains_key(table.name),
            "`{}` is not in the schema",
            table.name
        );
    }
}

const SECRET: &str = "SECRET-MARKER-7f3a";
const OTHER_USER: &str = "OTHER-USER-MARKER-7f3a";

async fn exec(db: &DatabaseConnection, sql: &str, values: Vec<sea_orm::Value>) {
    let result = db
        .execute(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            sql,
            values,
        ))
        .await;
    assert!(result.is_ok(), "statement failed: {sql}: {result:?}");
}

/// Insert a user whose sign-in material is filled with `marker`, plus one row
/// in every secret-bearing place.
async fn seed_user(db: &DatabaseConnection, id: Uuid, marker: &str) {
    let email = format!("{id}@example.test");
    exec(
        db,
        "INSERT INTO users (id, email, password_hash, totp_secret, tracking_start_date, created_at) \
         VALUES ($1, $2, $3, $3, DATE '2026-11-01', now())",
        vec![id.into(), email.into(), marker.into()],
    )
    .await;
    exec(
        db,
        "INSERT INTO budgets (id, user_id, name, effective_from, created_at) \
         VALUES ($1, $2, $3, DATE '2026-11-01', now())",
        vec![
            Uuid::new_v4().into(),
            id.into(),
            format!("budget {id}").into(),
        ],
    )
    .await;
    exec(
        db,
        "INSERT INTO plaid_items (id, user_id, institution_name, access_token_ref, sync_cursor, created_at) \
         VALUES ($1, $2, 'Test Bank', $3, $3, now())",
        vec![Uuid::new_v4().into(), id.into(), marker.into()],
    )
    .await;
    exec(
        db,
        "INSERT INTO inbound_emails (id, user_id, message_id, mailgun_token, received_at, sender, subject, kind, outcome) \
         VALUES ($1, $2, $1::text, $3, now(), 'orders@example.test', 'Your order', 'order', 'ignored')",
        vec![Uuid::new_v4().into(), id.into(), format!("{marker}-{id}").into()],
    )
    .await;
    exec(
        db,
        "INSERT INTO webauthn_credentials (id, user_id, credential_id, public_key, nickname, created_at) \
         VALUES ($1, $2, convert_to($3, 'UTF8'), convert_to($3, 'UTF8'), $3, now())",
        vec![Uuid::new_v4().into(), id.into(), format!("{marker}-{id}").into()],
    )
    .await;
    exec(
        db,
        "INSERT INTO login_challenges (id, user_id, code_hash, created_at, expires_at) \
         VALUES ($1, $2, $3, now(), now())",
        vec![Uuid::new_v4().into(), id.into(), marker.into()],
    )
    .await;
}

fn cell_text(cell: &ExportCell) -> String {
    match cell {
        ExportCell::Empty => String::new(),
        ExportCell::Text(t) => t.clone(),
        other => format!("{other:?}"),
    }
}

/// Secrets never reach the export, another user's rows never do either, and
/// the rendered workbook carries neither anywhere in its package.
#[tokio::test]
async fn export_is_scoped_and_carries_no_secrets() {
    let Some(db) = connect().await else { return };
    let me = Uuid::new_v4();
    let other = Uuid::new_v4();
    seed_user(&db, me, SECRET).await;
    seed_user(&db, other, OTHER_USER).await;

    // A second connection: under the dev-only `mock` feature SeaORM's
    // connection is not `Clone`.
    let Some(export_db) = connect().await else {
        return;
    };
    let repo = PostgresDataExportRepository::new(export_db);
    let result = repo.export_user_tables(UserId::new(me)).await;

    // Clean up before asserting, so a failure leaves no rows behind.
    for id in [me, other] {
        exec(&db, "DELETE FROM users WHERE id = $1", vec![id.into()]).await;
    }
    let sheets = result.expect("export succeeds");

    let names: Vec<&str> = sheets.iter().map(|s| s.table.as_str()).collect();
    let expected: Vec<&str> = EXPORTED_TABLES.iter().map(|t| t.name).collect();
    assert_eq!(names, expected, "one sheet per exported table, in order");

    let me_text = me.to_string();
    let other_text = other.to_string();
    let mut saw_me = false;
    for sheet in &sheets {
        for row in &sheet.rows {
            assert_eq!(
                row.len(),
                sheet.columns.len(),
                "ragged row in {}",
                sheet.table
            );
            for cell in row {
                let text = cell_text(cell);
                assert!(!text.contains(SECRET), "a secret reached `{}`", sheet.table);
                assert!(
                    !text.contains(OTHER_USER),
                    "another user's secret in `{}`",
                    sheet.table
                );
                assert!(
                    !text.contains(&other_text),
                    "another user's row in `{}`",
                    sheet.table
                );
                saw_me |= text.contains(&me_text);
            }
        }
    }
    assert!(saw_me, "the user's own rows are exported");
    let rows_in = |t: &str| {
        sheets
            .iter()
            .find(|s| s.table == t)
            .map_or(0, |s| s.rows.len())
    };
    assert_eq!(rows_in("users"), 1);
    assert_eq!(rows_in("budgets"), 1);
    assert_eq!(rows_in("plaid_items"), 1);
    assert_eq!(rows_in("inbound_emails"), 1);

    // The rendered package, every XML part of it, holds no secret either.
    let bytes = crate::xlsx_export::render_backup_workbook(&sheets).expect("workbook renders");
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).expect("xlsx is a zip");
    for i in 0..archive.len() {
        let mut part = archive.by_index(i).expect("package part");
        let mut xml = String::new();
        part.read_to_string(&mut xml).expect("UTF-8 part");
        assert!(!xml.contains(SECRET), "a secret is in {:?}", part.name());
        assert!(
            !xml.contains(OTHER_USER),
            "another user is in {:?}",
            part.name()
        );
    }
}
