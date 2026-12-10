//! `SeaORM` [`DataExportRepository`] implementation: the per-user spreadsheet
//! backup (backlog item 10).
//!
//! One `SELECT` per exported table (`SQL-DB-NPLUSONE-1`, `SPIRIT-OPTIMIZE-1`),
//! each scoped to the signed-in user (`BUDGET-AUTH-GATE-1`) and filtered on an
//! indexed column (`user_id`, `users.id`, or `categories.budget_id` through
//! `budgets.user_id`; `SQL-DB-INDEX-2`).
//!
//! All the reads run in ONE `REPEATABLE READ, READ ONLY` transaction, so the
//! workbook is a consistent snapshot: a transaction written mid-export cannot
//! appear on the `transactions` sheet while its month is missing from `months`.
//! That is why the reads run one after another instead of in parallel: queries
//! that must share one transaction are the named exception in
//! `ARCH-PARALLEL-INDEPENDENT-1`.
//!
//! The `SQL` is built from the fixed table and column lists in [`tables`]; no
//! user input reaches the statement text, and the user id is a bound parameter.
//! Only listed columns are selected, so an excluded secret column is never read
//! from the database at all.

pub(crate) mod tables;

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;

use std::fmt::Write as _;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use sea_orm::{
    AccessMode, ConnectionTrait, DatabaseBackend, DatabaseConnection, IsolationLevel, QueryResult,
    Statement, TransactionTrait,
};

use budget_domain::RepositoryError;
use budget_domain::data_export::{
    DataExportRepository, ExportCell, ExportSheet, MAX_ROWS_PER_SHEET,
};
use budget_domain::ids::UserId;

use crate::error::map_db_err;
use tables::{ColumnKind, EXPORTED_TABLES, ExportTable, UserScope};

/// `SeaORM`-backed [`DataExportRepository`].
pub struct PostgresDataExportRepository {
    db: DatabaseConnection,
}

impl PostgresDataExportRepository {
    /// Build the repository over a connection pool.
    #[must_use]
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

#[async_trait]
impl DataExportRepository for PostgresDataExportRepository {
    async fn export_user_tables(
        &self,
        user_id: UserId,
    ) -> Result<Vec<ExportSheet>, RepositoryError> {
        let txn = self
            .db
            .begin_with_config(
                Some(IsolationLevel::RepeatableRead),
                Some(AccessMode::ReadOnly),
            )
            .await
            .map_err(map_db_err)?;

        let mut sheets = Vec::with_capacity(EXPORTED_TABLES.len());
        for table in EXPORTED_TABLES {
            let stmt = Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                select_sql(table),
                vec![user_id.value().into()],
            );
            let rows = txn.query_all(stmt).await.map_err(map_db_err)?;
            if rows.len() > MAX_ROWS_PER_SHEET {
                return Err(RepositoryError::Database(format!(
                    "table `{}` has more than {MAX_ROWS_PER_SHEET} rows, more than one \
                     worksheet can hold",
                    table.name
                )));
            }
            let mut cells = Vec::with_capacity(rows.len());
            for row in &rows {
                cells.push(read_row(table, row)?);
            }
            sheets.push(ExportSheet {
                table: table.name.to_owned(),
                columns: table.columns.iter().map(|c| c.name.to_owned()).collect(),
                rows: cells,
            });
        }

        // Read-only: nothing to keep, but end the transaction explicitly
        // rather than relying on drop.
        txn.commit().await.map_err(map_db_err)?;
        Ok(sheets)
    }
}

/// The one `SELECT` for `table`: its listed columns only, scoped to the user
/// bound as `$1`, in a stable order, reading at most one row past the
/// worksheet limit (so an oversized table is detected without loading it all).
pub(crate) fn select_sql(table: &ExportTable) -> String {
    let mut sql = String::from("SELECT ");
    for (i, column) in table.columns.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        let name = column.name;
        // Writing to a String cannot fail.
        let _ = match column.kind {
            ColumnKind::Text => write!(sql, "\"{name}\"::text AS \"{name}\""),
            ColumnKind::Integer => write!(sql, "\"{name}\"::bigint AS \"{name}\""),
            ColumnKind::Money
            | ColumnKind::Quantity
            | ColumnKind::Bool
            | ColumnKind::Date
            | ColumnKind::Timestamp => write!(sql, "\"{name}\""),
        };
    }
    let _ = write!(sql, " FROM \"{}\" WHERE ", table.name);
    sql.push_str(match table.scope {
        UserScope::UserIdColumn => "\"user_id\" = $1",
        UserScope::OwnRow => "\"id\" = $1",
        UserScope::ThroughBudget => {
            "\"budget_id\" IN (SELECT \"id\" FROM \"budgets\" WHERE \"user_id\" = $1)"
        }
    });
    sql.push_str(" ORDER BY ");
    let order: Vec<String> = table.order_by.iter().map(|c| format!("\"{c}\"")).collect();
    sql.push_str(&order.join(", "));
    let _ = write!(sql, " LIMIT {}", MAX_ROWS_PER_SHEET + 1);
    sql
}

/// Read one row into cells, in column order, keeping each value's exact type.
fn read_row(table: &ExportTable, row: &QueryResult) -> Result<Vec<ExportCell>, RepositoryError> {
    let mut cells = Vec::with_capacity(table.columns.len());
    for (index, column) in table.columns.iter().enumerate() {
        let cell = match column.kind {
            ColumnKind::Text => get::<String>(row, index)?.map(ExportCell::Text),
            ColumnKind::Integer => get::<i64>(row, index)?.map(ExportCell::Integer),
            ColumnKind::Money => get::<Decimal>(row, index)?.map(ExportCell::Money),
            ColumnKind::Quantity => get::<Decimal>(row, index)?.map(ExportCell::Quantity),
            ColumnKind::Bool => get::<bool>(row, index)?.map(ExportCell::Bool),
            ColumnKind::Date => get::<NaiveDate>(row, index)?.map(ExportCell::Date),
            ColumnKind::Timestamp => get::<DateTime<Utc>>(row, index)?.map(ExportCell::Timestamp),
        };
        cells.push(cell.unwrap_or(ExportCell::Empty));
    }
    Ok(cells)
}

/// Read a nullable column by position.
fn get<T>(row: &QueryResult, index: usize) -> Result<Option<T>, RepositoryError>
where
    Option<T>: sea_orm::TryGetable,
{
    row.try_get_by_index::<Option<T>>(index).map_err(map_db_err)
}
