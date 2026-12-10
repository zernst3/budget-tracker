//! The spreadsheet data export (backlog item 10): one sheet per database table,
//! holding only the signed-in user's rows (`BUDGET-AUTH-GATE-1`).
//!
//! This module carries the domain-side shape of an export and the repository
//! port that produces it. It stays framework-free and WASM-clean
//! (`RUST-DOMAIN-1`): the `SQL` lives in `budget-infrastructure`
//! (`ARCH-STRICT-LAYERING-1`), and the workbook file format is written there too.
//!
//! ## Why a generic cell, not one struct per table
//!
//! A backup is a faithful copy of stored rows, column for column. Modelling it
//! as `(table, column names, rows of typed cells)` keeps the export a single
//! code path over every table, so adding a table to the export is a one-line
//! change rather than a new struct, mapper and writer
//! (`RUST-SEAORM-PROJECTION-TYPES-1`: the projection is named for the view, the
//! backup, not for any one entity). Each cell keeps its exact type: money stays a
//! [`Decimal`] (`BUDGET-MONEY-1`, `ARCH-EXACT-DECIMALS-1`), dates stay dates.

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;

use crate::error::RepositoryError;
use crate::ids::UserId;

/// The most data rows one worksheet can hold: Excel's 1,048,576-row limit less
/// the header row. A table larger than this fails the export loudly rather than
/// being cut short, and the read stops at this bound so an unexpectedly huge
/// table is never loaded into memory in full.
pub const MAX_ROWS_PER_SHEET: usize = 1_048_575;

/// One exported value, typed so the writer can render it faithfully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportCell {
    /// SQL `NULL`.
    Empty,
    /// Free text, UUIDs, enum labels and JSON documents.
    Text(String),
    /// Whole numbers (`INTEGER`, `BIGINT`).
    Integer(i64),
    /// A monetary amount (`NUMERIC(18,2)` and money-valued `NUMERIC`). Exact
    /// (`BUDGET-MONEY-1`); shown with two decimal places.
    Money(Decimal),
    /// A non-money exact quantity (share counts, unit prices). Exact; shown at
    /// its stored precision.
    Quantity(Decimal),
    /// `BOOLEAN`.
    Bool(bool),
    /// `DATE`.
    Date(NaiveDate),
    /// `TIMESTAMPTZ`, normalized to UTC (`ARCH-UTC-TIMESTAMPS-1`).
    Timestamp(DateTime<Utc>),
}

/// One exported table: its name, its exported column names (in order) and its
/// rows. Every row has exactly `columns.len()` cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportSheet {
    /// The database table name; also the worksheet name.
    pub table: String,
    /// The exported column names, in sheet order (the header row).
    pub columns: Vec<String>,
    /// The rows, each with one cell per column.
    pub rows: Vec<Vec<ExportCell>>,
}

/// Reads every exportable table for one user (`BUDGET-AUTH-GATE-1`: every query
/// is scoped to `user_id`).
///
/// Implementations never return authentication secrets: password hashes, TOTP
/// secrets, passkeys, login challenges, sessions, and any column holding a
/// token, key or secret are excluded at the source.
#[async_trait]
pub trait DataExportRepository: Send + Sync {
    /// One [`ExportSheet`] per exported table, in a fixed order, read from a
    /// single consistent snapshot.
    ///
    /// # Errors
    /// [`RepositoryError`] on any persistence failure, or when a table holds
    /// more rows than one worksheet can.
    async fn export_user_tables(
        &self,
        user_id: UserId,
    ) -> Result<Vec<ExportSheet>, RepositoryError>;
}
