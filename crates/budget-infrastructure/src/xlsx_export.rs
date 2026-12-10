//! Writes the spreadsheet backup (backlog item 10): one worksheet per exported
//! table, a bold header row of column names frozen at the top, and each value
//! written as its real Excel type.
//!
//! - **Money** is written as a number with a two-decimal format
//!   (`BUDGET-MONEY-1`). Excel stores numbers as 64-bit floats, so the
//!   `Decimal` is converted through its exact decimal text (not
//!   `Decimal::to_f64`, which can land one unit off) and checked: the float
//!   must read back as the same `Decimal`. A value with too many significant
//!   digits for a float (more than about 15) is written as exact text instead,
//!   so no amount is ever silently changed.
//! - **Quantities** (shares, unit prices) follow the same exact path with
//!   Excel's general format, so their stored precision shows.
//! - **Dates** and **timestamps** are real Excel dates (`yyyy-mm-dd`,
//!   `yyyy-mm-dd hh:mm:ss`). Timestamps are UTC (`ARCH-UTC-TIMESTAMPS-1`) and
//!   kept to the millisecond, the finest Excel shows.
//! - **Text** longer than Excel's 32,767-character cell limit (only a long AI
//!   review document could reach it) is cut to fit and ends with a marker
//!   giving the original length, rather than failing the whole backup.

use std::str::FromStr;

use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc};
use rust_decimal::Decimal;
use rust_xlsxwriter::{ExcelDateTime, Format, Workbook, Worksheet, XlsxError};

use budget_domain::data_export::{ExportCell, ExportSheet};

/// Excel's limit on the characters in one cell.
const MAX_CELL_CHARS: usize = 32_767;
/// Number format for money: thousands separators, exactly two decimals.
const MONEY_FORMAT: &str = "#,##0.00";
/// Number format for dates.
const DATE_FORMAT: &str = "yyyy-mm-dd";
/// Number format for UTC timestamps.
const TIMESTAMP_FORMAT: &str = "yyyy-mm-dd hh:mm:ss";

/// Failure to write the workbook.
#[derive(Debug, thiserror::Error)]
pub enum XlsxExportError {
    /// The writer rejected a value or the sheet layout.
    #[error("could not write the backup workbook: {0}")]
    Write(#[from] XlsxError),
}

/// The download filename for a backup taken on `date` (the caller passes the
/// date in the home timezone, D2): `budget-backup-YYYY-MM-DD.xlsx`.
#[must_use]
pub fn backup_filename(date: NaiveDate) -> String {
    format!("budget-backup-{}.xlsx", date.format("%Y-%m-%d"))
}

/// Render the sheets as one `.xlsx` workbook and return its bytes.
///
/// # Errors
/// [`XlsxExportError`] when a sheet name or value is rejected by the writer.
pub fn render_backup_workbook(sheets: &[ExportSheet]) -> Result<Vec<u8>, XlsxExportError> {
    let formats = Formats::new();
    let mut workbook = Workbook::new();
    for sheet in sheets {
        let worksheet = workbook.add_worksheet();
        write_sheet(worksheet, sheet, &formats)?;
    }
    Ok(workbook.save_to_buffer()?)
}

struct Formats {
    header: Format,
    money: Format,
    date: Format,
    timestamp: Format,
}

impl Formats {
    fn new() -> Self {
        Self {
            header: Format::new().set_bold(),
            money: Format::new().set_num_format(MONEY_FORMAT),
            date: Format::new().set_num_format(DATE_FORMAT),
            timestamp: Format::new().set_num_format(TIMESTAMP_FORMAT),
        }
    }
}

fn write_sheet(
    worksheet: &mut Worksheet,
    sheet: &ExportSheet,
    formats: &Formats,
) -> Result<(), XlsxExportError> {
    worksheet.set_name(&sheet.table)?;
    for (col, name) in sheet.columns.iter().enumerate() {
        worksheet.write_string_with_format(0, col_index(col)?, name, &formats.header)?;
    }
    // Keep the header row in view while scrolling.
    worksheet.set_freeze_panes(1, 0)?;

    for (r, row) in sheet.rows.iter().enumerate() {
        let excel_row = u32::try_from(r + 1).map_err(|_| XlsxError::RowColumnLimitError)?;
        for (c, cell) in row.iter().enumerate() {
            write_cell(worksheet, excel_row, col_index(c)?, cell, formats)?;
        }
    }
    worksheet.autofit();
    Ok(())
}

fn col_index(col: usize) -> Result<u16, XlsxError> {
    u16::try_from(col).map_err(|_| XlsxError::RowColumnLimitError)
}

fn write_cell(
    worksheet: &mut Worksheet,
    row: u32,
    col: u16,
    cell: &ExportCell,
    formats: &Formats,
) -> Result<(), XlsxError> {
    match cell {
        ExportCell::Empty => {}
        ExportCell::Text(text) => {
            worksheet.write_string(row, col, fit_cell_text(text))?;
        }
        ExportCell::Integer(value) => {
            // i64 beyond 2^53 cannot be an exact float: keep it as text.
            match exact_integer_f64(*value) {
                Some(number) => worksheet.write_number(row, col, number)?,
                None => worksheet.write_string(row, col, value.to_string())?,
            };
        }
        ExportCell::Money(value) => {
            match exact_f64(value) {
                Some(number) => {
                    worksheet.write_number_with_format(row, col, number, &formats.money)?
                }
                None => worksheet.write_string(row, col, value.to_string())?,
            };
        }
        ExportCell::Quantity(value) => {
            match exact_f64(value) {
                Some(number) => worksheet.write_number(row, col, number)?,
                None => worksheet.write_string(row, col, value.to_string())?,
            };
        }
        ExportCell::Bool(value) => {
            worksheet.write_boolean(row, col, *value)?;
        }
        ExportCell::Date(date) => match excel_date(*date) {
            Some(datetime) => {
                worksheet.write_datetime_with_format(row, col, &datetime, &formats.date)?;
            }
            None => {
                worksheet.write_string(row, col, date.format("%Y-%m-%d").to_string())?;
            }
        },
        ExportCell::Timestamp(at) => match excel_timestamp(*at) {
            Some(datetime) => {
                worksheet.write_datetime_with_format(row, col, &datetime, &formats.timestamp)?;
            }
            None => {
                worksheet.write_string(row, col, at.to_rfc3339())?;
            }
        },
    }
    Ok(())
}

/// The float Excel will store for `value`, only when it reads back as exactly
/// the same `Decimal` (`BUDGET-MONEY-1`: never a silent rounding change).
pub(crate) fn exact_f64(value: &Decimal) -> Option<f64> {
    // Parse the exact decimal text: the standard library parse is correctly
    // rounded to the nearest float.
    let number = f64::from_str(&value.to_string()).ok()?;
    if !number.is_finite() {
        return None;
    }
    // The float's shortest text form is what Excel shows and re-reads.
    let back = Decimal::from_str(&number.to_string()).ok()?;
    (back == *value).then_some(number)
}

/// `value` as a float only when the float is exact (|value| <= 2^53).
fn exact_integer_f64(value: i64) -> Option<f64> {
    const MAX_EXACT: i64 = 1 << 53;
    if (-MAX_EXACT..=MAX_EXACT).contains(&value) {
        // In range, the conversion is exact.
        #[allow(clippy::cast_precision_loss)]
        Some(value as f64)
    } else {
        None
    }
}

/// `text` cut to Excel's cell limit, with a marker giving the original length.
pub(crate) fn fit_cell_text(text: &str) -> String {
    let total = text.chars().count();
    if total <= MAX_CELL_CHARS {
        return text.to_owned();
    }
    let marker = format!(" [cut to fit one spreadsheet cell; full length {total} characters]");
    let keep = MAX_CELL_CHARS - marker.chars().count();
    let mut out: String = text.chars().take(keep).collect();
    out.push_str(&marker);
    out
}

/// A `DATE` as an Excel date; `None` outside Excel's 1900-9999 range.
fn excel_date(date: NaiveDate) -> Option<ExcelDateTime> {
    let year = u16::try_from(date.year()).ok()?;
    let month = u8::try_from(date.month()).ok()?;
    let day = u8::try_from(date.day()).ok()?;
    ExcelDateTime::from_ymd(year, month, day).ok()
}

/// A UTC timestamp as an Excel date-time, to the millisecond; `None` outside
/// Excel's range.
fn excel_timestamp(at: DateTime<Utc>) -> Option<ExcelDateTime> {
    let naive = at.naive_utc();
    let hour = u16::try_from(naive.hour()).ok()?;
    let minute = u8::try_from(naive.minute()).ok()?;
    let second = u8::try_from(naive.second()).ok()?;
    // A leap second shows as nanosecond >= 1e9; clamp it into the last milli.
    let milli = u16::try_from((naive.nanosecond() / 1_000_000).min(999)).ok()?;
    excel_date(naive.date())?
        .and_hms_milli(hour, minute, second, milli)
        .ok()
}

#[cfg(test)]
mod tests;
