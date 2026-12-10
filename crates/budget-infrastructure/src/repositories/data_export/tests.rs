//! Database-free guards on what the spreadsheet backup exports
//! (`ORCH-NEW-PATH-TESTS-1`). The live checks against a real schema and real
//! rows are in `tests/data_export_live.rs` (gated on `DATABASE_URL`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use super::select_sql;
use super::tables::{
    EXCLUDED_COLUMNS, EXCLUDED_TABLES, EXPORTED_TABLES, REVIEWED_SECRET_LOOKALIKES,
    SECRET_NAME_FRAGMENTS,
};

/// Every table name a migration creates (`CREATE TABLE IF NOT EXISTS <name>`;
/// the migration hygiene tests already require every `CREATE TABLE` to use that
/// form, `PROC-CI-MIGRATION-HYGIENE-1`).
fn tables_created_by_migrations() -> BTreeSet<String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../budget-migration/src");
    let mut tables = BTreeSet::new();
    for entry in std::fs::read_dir(&dir).expect("read the migration sources") {
        let path = entry.expect("a migration source entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("read a migration source");
        for line in source.lines() {
            let line = line.trim();
            if line.starts_with("//") {
                continue;
            }
            if let Some(rest) = line.strip_prefix("CREATE TABLE IF NOT EXISTS ") {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    tables.insert(name);
                }
            }
        }
    }
    tables
}

fn exported_names() -> BTreeSet<&'static str> {
    EXPORTED_TABLES.iter().map(|t| t.name).collect()
}

fn excluded_names() -> BTreeSet<&'static str> {
    EXCLUDED_TABLES.iter().map(|(name, _)| *name).collect()
}

/// A new table fails here until someone decides whether the backup includes it.
#[test]
fn every_migration_table_is_exported_or_explicitly_excluded() {
    let created = tables_created_by_migrations();
    // Guard the scan itself: if it ever finds nothing, the test would pass
    // vacuously.
    assert!(
        created.len() >= 20,
        "the migration scan found only {} tables: {created:?}",
        created.len()
    );
    let exported = exported_names();
    let excluded = excluded_names();
    let unclassified: Vec<&String> = created
        .iter()
        .filter(|t| !exported.contains(t.as_str()) && !excluded.contains(t.as_str()))
        .collect();
    assert!(
        unclassified.is_empty(),
        "these tables are neither exported nor on EXCLUDED_TABLES in \
         repositories/data_export/tables.rs; decide which: {unclassified:?}"
    );
}

#[test]
fn every_classified_table_exists_in_the_schema() {
    let created = tables_created_by_migrations();
    // Tables created outside the migrations (the session store's own table and
    // SeaORM's bookkeeping) are checked against the live schema instead.
    let outside_migrations = ["tower_sessions.session", "seaql_migrations"];
    for name in exported_names().into_iter().chain(excluded_names()) {
        if outside_migrations.contains(&name) {
            continue;
        }
        assert!(
            created.contains(name),
            "`{name}` is classified for the backup but no migration creates it"
        );
    }
}

#[test]
fn no_table_is_both_exported_and_excluded_and_none_twice() {
    let exported = exported_names();
    let excluded = excluded_names();
    assert_eq!(
        exported.len(),
        EXPORTED_TABLES.len(),
        "a table is exported twice"
    );
    assert_eq!(
        excluded.len(),
        EXCLUDED_TABLES.len(),
        "a table is excluded twice"
    );
    let both: Vec<_> = exported.intersection(&excluded).collect();
    assert!(both.is_empty(), "exported and excluded at once: {both:?}");
}

#[test]
fn excluded_columns_belong_to_exported_tables_and_are_not_selected() {
    for (table, column, _) in EXCLUDED_COLUMNS {
        let spec = EXPORTED_TABLES.iter().find(|t| t.name == *table);
        assert!(
            spec.is_some(),
            "excluded column {table}.{column}: its table is not exported"
        );
        assert!(
            spec.into_iter()
                .flat_map(|t| t.columns.iter())
                .all(|c| c.name != *column),
            "{table}.{column} is both exported and excluded"
        );
    }
}

/// The secrets the owner named must stay on the exclusion lists.
#[test]
fn the_named_auth_secrets_are_excluded() {
    let excluded = excluded_names();
    for table in [
        "webauthn_credentials",
        "login_challenges",
        "tower_sessions.session",
    ] {
        assert!(excluded.contains(table), "`{table}` must be excluded");
    }
    for (table, column) in [
        ("users", "password_hash"),
        ("users", "totp_secret"),
        ("plaid_items", "access_token_ref"),
        ("plaid_items", "sync_cursor"),
        ("inbound_emails", "mailgun_token"),
    ] {
        assert!(
            EXCLUDED_COLUMNS
                .iter()
                .any(|(t, c, _)| *t == table && *c == column),
            "{table}.{column} must be excluded"
        );
    }
}

/// No exported column looks like a secret, unless it was reviewed and listed.
#[test]
fn no_exported_column_has_a_secret_looking_name() {
    for table in EXPORTED_TABLES {
        for column in table.columns {
            let lower = column.name.to_ascii_lowercase();
            let looks_secret = SECRET_NAME_FRAGMENTS.iter().any(|f| lower.contains(f));
            let reviewed = REVIEWED_SECRET_LOOKALIKES
                .iter()
                .any(|(t, c, _)| *t == table.name && *c == column.name);
            assert!(
                !looks_secret || reviewed,
                "{}.{} looks like it may hold a secret; exclude it or add it to \
                 REVIEWED_SECRET_LOOKALIKES with a reason",
                table.name,
                column.name
            );
        }
    }
}

/// The generated SQL never reads an excluded column or a column of an
/// excluded table, so a secret cannot reach the output even by accident.
#[test]
fn generated_sql_never_reads_a_secret_column() {
    let forbidden = [
        "password_hash",
        "totp_secret",
        "access_token_ref",
        "sync_cursor",
        "mailgun_token",
        "code_hash",
        "credential_id",
        "public_key",
        "webauthn_credentials",
        "login_challenges",
        "tower_sessions",
    ];
    for table in EXPORTED_TABLES {
        let sql = select_sql(table);
        for needle in forbidden {
            assert!(
                !sql.contains(needle),
                "the `{}` export reads `{needle}`: {sql}",
                table.name
            );
        }
    }
}

#[test]
fn every_query_is_scoped_to_the_bound_user() {
    for table in EXPORTED_TABLES {
        let sql = select_sql(table);
        assert!(
            sql.contains("= $1"),
            "`{}` is not scoped: {sql}",
            table.name
        );
        assert!(
            sql.contains(" ORDER BY "),
            "`{}` is unordered: {sql}",
            table.name
        );
        assert!(
            sql.contains(" LIMIT "),
            "`{}` is unbounded: {sql}",
            table.name
        );
    }
}

#[test]
fn sheet_names_fit_excel_and_columns_are_unique() {
    for table in EXPORTED_TABLES {
        assert!(
            table.name.chars().count() <= 31,
            "`{}` is longer than Excel's 31-character sheet-name limit",
            table.name
        );
        let names: BTreeSet<_> = table.columns.iter().map(|c| c.name).collect();
        assert_eq!(
            names.len(),
            table.columns.len(),
            "`{}` lists a column twice",
            table.name
        );
        for order in table.order_by {
            assert!(
                names.contains(order),
                "`{}` orders by `{order}`, which it does not export",
                table.name
            );
        }
    }
}

#[test]
fn select_sql_has_the_expected_shape() {
    let users = EXPORTED_TABLES
        .iter()
        .find(|t| t.name == "users")
        .expect("users is exported");
    assert_eq!(
        select_sql(users),
        "SELECT \"id\"::text AS \"id\", \"email\"::text AS \"email\", \
         \"tracking_start_date\", \"created_at\", \"ledger_plaid_mode\", \
         \"portfolio_plaid_mode\", \"ledger_plaid_since\" FROM \"users\" \
         WHERE \"id\" = $1 ORDER BY \"id\" LIMIT 1048576"
    );
    let categories = EXPORTED_TABLES
        .iter()
        .find(|t| t.name == "categories")
        .expect("categories is exported");
    assert!(select_sql(categories).contains(
        "WHERE \"budget_id\" IN (SELECT \"id\" FROM \"budgets\" WHERE \"user_id\" = $1)"
    ));
}
