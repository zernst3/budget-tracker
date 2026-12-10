//! Round-trip checks for the backup workbook writer: write a small workbook,
//! read it back with an independent reader (`calamine`), and compare
//! (`ORCH-NEW-PATH-TESTS-1`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Cursor, Read};
use std::str::FromStr;

use calamine::{Data, Reader, Xlsx};
use chrono::{NaiveDate, TimeZone, Utc};
use rust_decimal::Decimal;

use budget_domain::data_export::{ExportCell, ExportSheet};

use super::{MAX_CELL_CHARS, backup_filename, exact_f64, fit_cell_text, render_backup_workbook};

fn dec(text: &str) -> Decimal {
    Decimal::from_str(text).unwrap()
}

fn sample_sheets() -> Vec<ExportSheet> {
    vec![
        ExportSheet {
            table: "transactions".to_owned(),
            columns: vec![
                "id".to_owned(),
                "date".to_owned(),
                "amount".to_owned(),
                "is_transfer".to_owned(),
                "created_at".to_owned(),
                "comment".to_owned(),
            ],
            rows: vec![
                vec![
                    ExportCell::Text("00000000-0000-4000-8000-000000000001".to_owned()),
                    ExportCell::Date(NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()),
                    ExportCell::Money(dec("-1234.56")),
                    ExportCell::Bool(false),
                    ExportCell::Timestamp(Utc.with_ymd_and_hms(2026, 12, 1, 14, 5, 9).unwrap()),
                    ExportCell::Empty,
                ],
                vec![
                    ExportCell::Text("00000000-0000-4000-8000-000000000002".to_owned()),
                    ExportCell::Date(NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()),
                    // 0.1 + 0.2 territory: classic float-rounding trap values.
                    ExportCell::Money(dec("0.30")),
                    ExportCell::Bool(true),
                    ExportCell::Timestamp(Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 0).unwrap()),
                    ExportCell::Text("Groceries".to_owned()),
                ],
            ],
        },
        ExportSheet {
            table: "positions".to_owned(),
            columns: vec![
                "ticker".to_owned(),
                "shares".to_owned(),
                "sort_order".to_owned(),
            ],
            rows: vec![vec![
                ExportCell::Text("TEST".to_owned()),
                ExportCell::Quantity(dec("12.345678")),
                ExportCell::Integer(7),
            ]],
        },
        ExportSheet {
            table: "funds".to_owned(),
            columns: vec!["id".to_owned(), "balance".to_owned()],
            rows: vec![],
        },
    ]
}

fn read_back(bytes: &[u8]) -> Xlsx<Cursor<Vec<u8>>> {
    Xlsx::new(Cursor::new(bytes.to_vec())).expect("calamine opens the workbook")
}

#[test]
fn round_trip_keeps_sheets_headers_and_values() {
    let bytes = render_backup_workbook(&sample_sheets()).expect("workbook renders");
    let mut book = read_back(&bytes);

    assert_eq!(
        book.sheet_names(),
        vec!["transactions", "positions", "funds"],
        "one sheet per table, in order"
    );

    let txns = book
        .worksheet_range("transactions")
        .expect("transactions sheet");
    let rows: Vec<&[Data]> = txns.rows().collect();
    assert_eq!(rows.len(), 3, "header plus two rows");
    assert_eq!(
        rows[0],
        &[
            Data::String("id".into()),
            Data::String("date".into()),
            Data::String("amount".into()),
            Data::String("is_transfer".into()),
            Data::String("created_at".into()),
            Data::String("comment".into()),
        ][..]
    );

    // Money comes back as a number that converts to the same exact Decimal.
    let amounts: Vec<Option<Decimal>> = rows[1..]
        .iter()
        .map(|r| match &r[2] {
            Data::Float(f) => Decimal::from_str(&f.to_string()).ok(),
            _ => None,
        })
        .collect();
    assert_eq!(amounts, vec![Some(dec("-1234.56")), Some(dec("0.30"))]);

    // Dates are real Excel dates (calamine sees a date-formatted serial).
    let as_datetime = |cell: &Data| match cell {
        Data::DateTime(dt) => dt.as_datetime(),
        _ => None,
    };
    assert_eq!(
        as_datetime(&rows[1][1]).map(|d| d.date()),
        NaiveDate::from_ymd_opt(2026, 11, 30),
        "date cell read back as {:?}",
        rows[1][1]
    );
    assert_eq!(
        as_datetime(&rows[1][4]),
        NaiveDate::from_ymd_opt(2026, 12, 1)
            .unwrap()
            .and_hms_opt(14, 5, 9),
        "timestamp cell read back as {:?}",
        rows[1][4]
    );

    assert_eq!(rows[1][3], Data::Bool(false));
    assert_eq!(rows[2][3], Data::Bool(true));
    assert_eq!(rows[1][5], Data::Empty);
    assert_eq!(rows[2][5], Data::String("Groceries".into()));

    let positions = book.worksheet_range("positions").expect("positions sheet");
    let pos: Vec<&[Data]> = positions.rows().collect();
    assert_eq!(pos[1][0], Data::String("TEST".into()));
    assert_eq!(pos[1][1], Data::Float(12.345_678));
    assert_eq!(pos[1][2], Data::Float(7.0));

    // An empty table still gets its sheet and header row.
    let funds = book.worksheet_range("funds").expect("funds sheet");
    let header: Vec<&[Data]> = funds.rows().collect();
    assert_eq!(header.len(), 1);
    assert_eq!(
        header[0],
        &[Data::String("id".into()), Data::String("balance".into())][..]
    );
}

/// Read one part of the `.xlsx` package (a zip archive).
fn package_part(bytes: &[u8], name: &str) -> String {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes.to_vec())).expect("xlsx is a zip");
    let mut part = archive.by_name(name).expect("package part exists");
    let mut xml = String::new();
    part.read_to_string(&mut xml).expect("part is UTF-8 XML");
    xml
}

#[test]
fn header_row_is_frozen_and_money_has_two_decimal_format() {
    let bytes = render_backup_workbook(&sample_sheets()).expect("workbook renders");
    for sheet in 1..=3 {
        let xml = package_part(&bytes, &format!("xl/worksheets/sheet{sheet}.xml"));
        assert!(
            xml.contains(r#"ySplit="1""#) && xml.contains(r#"state="frozen""#),
            "sheet{sheet} must freeze the header row"
        );
    }
    let styles = package_part(&bytes, "xl/styles.xml");
    assert!(
        styles.contains(r##"formatCode="#,##0.00""##),
        "money format"
    );
    assert!(styles.contains(r#"formatCode="yyyy-mm-dd""#), "date format");
    // The money cell is stored as the exact decimal text, not a float artefact.
    let txns = package_part(&bytes, "xl/worksheets/sheet1.xml");
    assert!(txns.contains("<v>-1234.56</v>"), "{txns}");
    assert!(txns.contains("<v>0.3</v>"), "{txns}");
}

#[test]
fn exact_f64_refuses_values_a_float_cannot_hold() {
    assert_eq!(exact_f64(&dec("1234.56")), Some(1234.56));
    assert_eq!(exact_f64(&dec("-0.01")), Some(-0.01));
    // 18 significant digits: no f64 holds this exactly.
    assert_eq!(exact_f64(&dec("1234567890123456.78")), None);
}

#[test]
fn values_too_precise_for_a_float_are_kept_as_exact_text() {
    let sheets = vec![ExportSheet {
        table: "funds".to_owned(),
        columns: vec!["balance".to_owned()],
        rows: vec![vec![ExportCell::Money(dec("1234567890123456.78"))]],
    }];
    let bytes = render_backup_workbook(&sheets).expect("workbook renders");
    let mut book = read_back(&bytes);
    let range = book.worksheet_range("funds").expect("funds sheet");
    let rows: Vec<&[Data]> = range.rows().collect();
    assert_eq!(rows[1][0], Data::String("1234567890123456.78".into()));
}

#[test]
fn over_long_text_is_cut_with_a_marker_not_an_error() {
    let long = "x".repeat(MAX_CELL_CHARS + 10);
    let fitted = fit_cell_text(&long);
    assert_eq!(fitted.chars().count(), MAX_CELL_CHARS);
    assert!(fitted.ends_with(&format!("full length {} characters]", MAX_CELL_CHARS + 10)));
    assert_eq!(fit_cell_text("short"), "short");

    let sheets = vec![ExportSheet {
        table: "review_runs".to_owned(),
        columns: vec!["raw_output".to_owned()],
        rows: vec![vec![ExportCell::Text(long)]],
    }];
    assert!(render_backup_workbook(&sheets).is_ok());
}

#[test]
fn filename_is_dated() {
    assert_eq!(
        backup_filename(NaiveDate::from_ymd_opt(2026, 12, 10).unwrap()),
        "budget-backup-2026-12-10.xlsx"
    );
}
