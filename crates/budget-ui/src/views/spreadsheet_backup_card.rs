//! Spreadsheet backup card rendered on `/account` (Settings), backlog item 10.
//!
//! One link that downloads the signed-in user's data as an `.xlsx` workbook,
//! one sheet per table, from the `download_backup_xlsx` server function. It is
//! a plain download link (the browser saves the file itself), so it works in
//! the cloud deployment, where the `pg_dump` "Back up now" cannot.

use dioxus::prelude::*;

use crate::services::BACKUP_XLSX_PATH;

/// Spreadsheet backup card for `/account`.
#[component]
#[must_use]
pub fn SpreadsheetBackupCard() -> Element {
    rsx! {
        section { class: "account-card account-card--wide",
            h2 { class: "account-card__title", "Spreadsheet backup" }
            p { class: "account-card__lead",
                "Download all of your budget data as one Excel workbook, one sheet per "
                "table. Amounts keep their exact cents; dates are real dates; times are UTC. "
                "Sign-in secrets (password, passkeys, sign-in codes, sessions) and bank "
                "access tokens are never included."
            }
            div { class: "settings-income-row",
                a {
                    class: "pull-btn",
                    href: BACKUP_XLSX_PATH,
                    download: "",
                    style: "text-decoration: none; display: inline-block;",
                    "Download backup (.xlsx)"
                }
            }
        }
    }
}
