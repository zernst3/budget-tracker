//! Bank & credit-card CSV import server functions (`BUDGET-AUTH-GATE-1`,
//! `BUDGET-CUTOVER-1`, `BUDGET-STATUS-DRIVES-INCLUSION-1`,
//! `ARCH-BOUNDARY-VALIDATION-1`, `RUST-DIOXUS-9`, `SPIRIT-FILE-SIZE-1`).
//!
//! Two authenticated intake paths that share [`budget_app_services::CsvImportService`]:
//! - [`upload_bank_csv`] — primary in-app browser upload from the `/pending`
//!   Import Bank CSV modal dialog (zero filesystem dependency; works locally and
//!   on hosted deployments).
//! - [`scan_bank_csv_folder`] — legacy local drop-folder scanner (`CSV_IMPORT_DIR`,
//!   default `./imports/bank/`), archiving scrubbed copies into `processed/`.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Wire DTOs (WASM-clean — ARCH-API-DTOS-1)
// ---------------------------------------------------------------------------

/// One CSV file uploaded directly from the browser via the Import Bank CSV
/// dialog (`ARCH-API-DTOS-1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadedCsvFileDto {
    /// Client-supplied display filename (sanitized on the server; never used
    /// as a filesystem path).
    pub filename: String,
    /// Raw CSV text read in the browser.
    pub content: String,
}

/// The outcome of scanning or uploading bank/card CSV statements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsvScanResultDto {
    /// Source label (`"upload"` for browser uploads, or the scanned folder path).
    pub folder: String,
    /// Number of CSV files successfully imported.
    pub files_processed: u32,
    /// New settled transactions written into the triage inbox.
    pub imported: u32,
    /// Rows skipped because an identical CSV dedup key already existed.
    pub skipped_duplicates: u32,
    /// Rows skipped because their date preceded `tracking_start_date`.
    pub skipped_before_cutover: u32,
    /// Rows skipped because their status column marked them `Pending`.
    pub skipped_pending: u32,
    /// Total rows now awaiting triage in `/pending`.
    pub pending_inbox_size: u32,
    /// Any per-file errors encountered during import.
    pub errors: Vec<String>,
}

// ---------------------------------------------------------------------------
// Boundary validation & sanitization helpers (ARCH-BOUNDARY-VALIDATION-1)
// ---------------------------------------------------------------------------

/// Maximum number of CSV files accepted in one browser upload.
pub const MAX_UPLOAD_FILES: usize = 20;

/// Maximum byte size of a single uploaded CSV file (5 MiB).
pub const MAX_UPLOAD_FILE_BYTES: usize = 5 * 1024 * 1024;

/// Maximum combined byte size of all files in one upload request (10 MiB).
pub const MAX_UPLOAD_TOTAL_BYTES: usize = 10 * 1024 * 1024;

/// Validate an uploaded bank-CSV batch at the boundary before invoking
/// `CsvImportService` (`ARCH-BOUNDARY-VALIDATION-1`).
///
/// # Errors
///
/// Returns a human-readable validation error string when the batch is empty,
/// exceeds [`MAX_UPLOAD_FILES`], or exceeds per-file / combined size caps.
#[cfg(feature = "server")]
pub(crate) fn validate_uploaded_csv_files(files: &[UploadedCsvFileDto]) -> Result<(), String> {
    if files.is_empty() {
        return Err("Select at least one CSV file or paste CSV text to import.".to_owned());
    }
    if files.len() > MAX_UPLOAD_FILES {
        return Err(format!(
            "Too many files ({}); upload at most {MAX_UPLOAD_FILES} CSV files at once.",
            files.len()
        ));
    }
    let mut total_bytes: usize = 0;
    for file in files {
        let label = sanitize_upload_label(&file.filename);
        let bytes = file.content.len();
        if bytes > MAX_UPLOAD_FILE_BYTES {
            return Err(format!("{label}: file exceeds the 5 MiB limit."));
        }
        total_bytes = total_bytes.saturating_add(bytes);
    }
    if total_bytes > MAX_UPLOAD_TOTAL_BYTES {
        return Err("Combined CSV upload exceeds the 10 MiB limit.".to_owned());
    }
    Ok(())
}

/// Strip directory prefixes and scrub potential bank/card digits from a
/// client-supplied filename before echoing it in any status or error string.
#[cfg(feature = "server")]
pub(crate) fn sanitize_upload_label(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .map(str::trim)
        .unwrap_or_default();
    if base.is_empty() {
        return "uploaded.csv".to_owned();
    }
    let scrubbed = budget_app_services::strip_sensitive_account_info(base);
    let trimmed = scrubbed.trim();
    if trimmed.is_empty() {
        "uploaded.csv".to_owned()
    } else {
        trimmed.chars().take(120).collect()
    }
}

#[cfg(feature = "server")]
async fn resolve_or_create_csv_account(
    accounts: &dyn budget_domain::repositories::PlaidItemRepository,
    user_id: budget_domain::ids::UserId,
    institution: Option<&str>,
    mask: Option<&str>,
) -> Option<budget_domain::ids::AccountId> {
    use budget_domain::account::{Account, format_institution_mask_label};
    use budget_domain::enums::AccountType;
    use budget_domain::ids::AccountId;

    let existing = accounts.list_accounts(user_id).await.ok()?;
    if let Some(found) = existing.iter().find(|a| {
        let inst_match = match (a.institution_name.as_deref(), institution) {
            (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
            (None, None) => true,
            _ => false,
        };
        let mask_match = match (a.account_mask.as_deref(), mask) {
            (Some(x), Some(y)) => x == y,
            (None, None) => true,
            _ => false,
        };
        inst_match && mask_match
    }) {
        return Some(found.id);
    }

    let display = format_institution_mask_label(institution, mask)?;
    let acct_type = if institution.is_some_and(|i| {
        let l = i.to_ascii_lowercase();
        l.contains("synchrony") || l.contains("amex") || l.contains("american express")
    }) {
        AccountType::Credit
    } else {
        AccountType::Checking
    };
    let created = Account {
        id: AccountId::generate(),
        user_id,
        name: display,
        account_type: acct_type,
        plaid_account_id: None,
        plaid_item_id: None,
        institution_name: institution.map(str::to_owned),
        account_mask: mask.map(str::to_owned),
    };
    accounts.save_account(&created, None).await.ok()?;
    Some(created.id)
}

#[cfg(feature = "server")]
fn domain_error(e: &budget_domain::DomainError) -> dioxus::prelude::ServerFnError {
    dioxus::prelude::ServerFnError::ServerError {
        message: e.to_string(),
        code: 500,
        details: None,
    }
}

// ---------------------------------------------------------------------------
// Server functions (BUDGET-AUTH-GATE-1, RUST-DIOXUS-9)
// ---------------------------------------------------------------------------

/// Import one or more bank/credit-card CSV files uploaded directly from the
/// browser dialog (`BUDGET-AUTH-GATE-1`, `BUDGET-CUTOVER-1`,
/// `BUDGET-STATUS-DRIVES-INCLUSION-1`, `ARCH-BOUNDARY-VALIDATION-1`).
///
/// Reuses [`budget_app_services::CsvImportService::import_csv_text`] with the
/// same `"bank"` tag so folder scans and browser uploads share deterministic
/// deduplication, mechanical PII scrubbing, and cutover filtering without
/// touching the local filesystem.
///
/// # Errors
///
/// `ServerFnError` (HTTP 401) without a valid session; HTTP 400 when the upload
/// batch is empty or exceeds size/count caps; HTTP 500 on persistence failures.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
// `imported` is the row counter and `importer` is the service: distinct roles, so keep both names.
#[allow(clippy::similar_names)]
pub async fn upload_bank_csv(
    files: Vec<UploadedCsvFileDto>,
) -> Result<CsvScanResultDto, dioxus::prelude::ServerFnError> {
    use std::sync::Arc;

    use budget_app_services::CsvImportService;

    use crate::server_state::{AppState, MonthViewState, TriageState};
    use crate::services::gate::require_authed_user;

    use dioxus::fullstack::FullstackContext;
    use dioxus::fullstack::axum::Extension;

    let user = require_authed_user().await?;
    // In Ledger Plaid mode Plaid is the source of truth: a CSV import would create
    // a second copy of every Plaid-synced charge (different dedup keys).
    crate::services::data_source::require_ledger_csv_mode(user.id(), "Bank CSV import").await?;
    validate_uploaded_csv_files(&files).map_err(|message| {
        dioxus::prelude::ServerFnError::ServerError {
            message,
            code: 400,
            details: None,
        }
    })?;

    let Extension(app) = FullstackContext::extract::<Extension<AppState>, _>()
        .await
        .map_err(|_| dioxus::prelude::ServerFnError::ServerError {
            message: "app state unavailable (wiring fault)".to_owned(),
            code: 500,
            details: None,
        })?;
    let month_view = MonthViewState::extract().await?;
    let triage = TriageState::extract().await?;

    let importer = CsvImportService::new(
        Arc::clone(&app.users),
        Arc::clone(&month_view.months),
        Arc::clone(&month_view.transactions),
        Arc::clone(&month_view.lifecycle),
    );

    let mut files_processed: usize = 0;
    let mut imported: usize = 0;
    let mut skipped_duplicates: usize = 0;
    let mut skipped_before_cutover: usize = 0;
    let mut skipped_pending: usize = 0;
    let mut errors = Vec::new();

    for file in files {
        let label = sanitize_upload_label(&file.filename);
        if file.content.trim().is_empty() {
            errors.push(format!("{label}: file is empty"));
            continue;
        }
        // Detect bank institution + last-4 digits from filename/header and link
        // to an existing or newly-created Account row when available (m0012).
        let (inst, mask) =
            budget_domain::account::detect_institution_and_mask(&file.filename, &file.content);
        let linked_account_id = match (&triage.accounts, inst.as_deref(), mask.as_deref()) {
            (Some(acct_repo), Some(_), _) | (Some(acct_repo), _, Some(_)) => {
                resolve_or_create_csv_account(
                    acct_repo.as_ref(),
                    user.id(),
                    inst.as_deref(),
                    mask.as_deref(),
                )
                .await
            }
            _ => None,
        };
        match importer
            .import_csv_text_for_account(user.id(), "bank", &file.content, linked_account_id)
            .await
        {
            Ok(summary) => {
                let total_seen = summary.imported
                    + summary.skipped_duplicates
                    + summary.skipped_before_cutover
                    + summary.skipped_pending;
                if total_seen == 0 {
                    errors.push(format!("{label}: no recognizable bank CSV rows found"));
                    continue;
                }
                imported += summary.imported;
                skipped_duplicates += summary.skipped_duplicates;
                skipped_before_cutover += summary.skipped_before_cutover;
                skipped_pending += summary.skipped_pending;
                files_processed += 1;

                // If this checking/savings CSV carries an ending or running cash
                // balance, record it in `cash_balances` so it updates Net Worth
                // and Personal Cash on `/portfolio` (`BUDGET-CASH-1`: never enters
                // monthly budget math).
                //
                // Only when the file says which account it is. A balance from an
                // unnamed file (Bank of America's default `stmt.csv`) is not
                // guessed onto some label: that once created a "Chase" cash row
                // from a Bank of America statement. The user is told instead.
                let ending = budget_app_services::extract_bank_csv_ending_balance(&file.content);
                let named = budget_domain::account::format_institution_mask_label(
                    inst.as_deref(),
                    mask.as_deref(),
                );
                if ending.is_some() && named.is_none() {
                    errors.push(format!(
                        "{label}: transactions imported, but its ending balance was not \
                         recorded because the file does not say which bank account it is \
                         from. Rename the file with the bank and last digits (for example \
                         BoA_9428.csv) and import it again to record the balance."
                    ));
                }
                if let (Some(ending_bal), Some(cash_label)) = (ending, named)
                    && let Ok(portfolio) = crate::server_state::PortfolioState::extract().await
                {
                    let existing_reserved = portfolio
                        .balance_source
                        .balances_for_user(user.id())
                        .await
                        .ok()
                        .and_then(|list| {
                            list.into_iter()
                                .find(|b| b.account_label == cash_label)
                                .map(|b| b.reserved)
                        })
                        .unwrap_or(false);
                    let cb = budget_domain::portfolio::CashBalance {
                        account_label: cash_label,
                        balance: ending_bal,
                        reserved: existing_reserved,
                    };
                    if let Err(e) = portfolio.balance_source.upsert(user.id(), &cb).await {
                        tracing::warn!("failed to upsert checking/savings cash balance: {e}");
                    }
                }
            }
            Err(e) => errors.push(format!("{label}: import error ({e})")),
        }
    }

    let inbox = triage
        .triage
        .pending_inbox(user.id())
        .await
        .map_err(|e| domain_error(&e))?;

    Ok(CsvScanResultDto {
        folder: "upload".to_owned(),
        files_processed: u32::try_from(files_processed).unwrap_or(u32::MAX),
        imported: u32::try_from(imported).unwrap_or(u32::MAX),
        skipped_duplicates: u32::try_from(skipped_duplicates).unwrap_or(u32::MAX),
        skipped_before_cutover: u32::try_from(skipped_before_cutover).unwrap_or(u32::MAX),
        skipped_pending: u32::try_from(skipped_pending).unwrap_or(u32::MAX),
        pending_inbox_size: u32::try_from(inbox.len()).unwrap_or(u32::MAX),
        errors,
    })
}

/// Scan the local bank/credit-card CSV drop-folder (`CSV_IMPORT_DIR`, default
/// `./imports/bank/`), deduplicate against existing transactions, skip rows
/// before `tracking_start_date` (`BUDGET-CUTOVER-1`) or marked `Pending`
/// (`BUDGET-STATUS-DRIVES-INCLUSION-1`), archive processed files into
/// `<folder>/processed/`, and return the summary (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
///
/// `ServerFnError` (HTTP 401) without a valid session; HTTP 500 on I/O or
/// persistence failures.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
// `imported` is the row counter and `importer` is the service: distinct roles, so keep both names.
#[allow(clippy::similar_names)]
pub async fn scan_bank_csv_folder() -> Result<CsvScanResultDto, dioxus::prelude::ServerFnError> {
    use std::path::PathBuf;
    use std::sync::Arc;

    use budget_app_services::CsvImportService;

    use crate::server_state::{AppState, MonthViewState, TriageState};
    use crate::services::gate::require_authed_user;

    use dioxus::fullstack::FullstackContext;
    use dioxus::fullstack::axum::Extension;

    let user = require_authed_user().await?;
    crate::services::data_source::require_ledger_csv_mode(user.id(), "Bank CSV folder scan")
        .await?;
    let Extension(app) = FullstackContext::extract::<Extension<AppState>, _>()
        .await
        .map_err(|_| dioxus::prelude::ServerFnError::ServerError {
            message: "app state unavailable (wiring fault)".to_owned(),
            code: 500,
            details: None,
        })?;
    let month_view = MonthViewState::extract().await?;
    let triage = TriageState::extract().await?;

    let folder_str =
        std::env::var("CSV_IMPORT_DIR").unwrap_or_else(|_| "./imports/bank".to_owned());
    let dir = PathBuf::from(&folder_str);
    std::fs::create_dir_all(&dir).map_err(|e| dioxus::prelude::ServerFnError::ServerError {
        message: format!("could not create CSV import folder '{folder_str}': {e}"),
        code: 500,
        details: None,
    })?;

    let mut csv_files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| dioxus::prelude::ServerFnError::ServerError {
            message: format!("could not read CSV import folder '{folder_str}': {e}"),
            code: 500,
            details: None,
        })?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
        })
        .collect();
    csv_files.sort();

    let importer = CsvImportService::new(
        Arc::clone(&app.users),
        Arc::clone(&month_view.months),
        Arc::clone(&month_view.transactions),
        Arc::clone(&month_view.lifecycle),
    );

    let processed_dir = dir.join("processed");
    let mut files_processed: usize = 0;
    let mut imported: usize = 0;
    let mut skipped_duplicates: usize = 0;
    let mut skipped_before_cutover: usize = 0;
    let mut skipped_pending: usize = 0;
    let mut errors = Vec::new();

    for (file_idx, path) in csv_files.into_iter().enumerate() {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                errors.push(format!("{}: read error ({e})", path.display()));
                continue;
            }
        };

        // Use a stable tag ("bank") rather than raw date-stamped filenames so
        // overlapping exports (`Chase_Jan15.csv`, `Chase_Jan22.csv`) deduplicate
        // reliably and raw filenames never affect hashing.
        match importer.import_csv_text(user.id(), "bank", &text).await {
            Ok(summary) => {
                let total_seen = summary.imported
                    + summary.skipped_duplicates
                    + summary.skipped_before_cutover
                    + summary.skipped_pending;
                if total_seen == 0 {
                    errors.push(format!(
                        "{}: no recognizable bank CSV rows found (file left in folder)",
                        path.display()
                    ));
                    continue;
                }
                imported += summary.imported;
                skipped_duplicates += summary.skipped_duplicates;
                skipped_before_cutover += summary.skipped_before_cutover;
                skipped_pending += summary.skipped_pending;

                if let Err(e) = std::fs::create_dir_all(&processed_dir) {
                    errors.push(format!("create processed dir failed: {e}"));
                    continue;
                }
                // Archive with a sanitized filename (never carry bank filenames
                // containing card/account digits into processed/).
                let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
                let dest = processed_dir.join(format!("{ts}_bank_{file_idx}.csv"));
                let scrubbed = budget_app_services::sanitize_csv_for_archive(&text);
                if let Err(e) =
                    std::fs::write(&dest, scrubbed).and_then(|()| std::fs::remove_file(&path))
                {
                    errors.push(format!("{}: archive failed ({e})", path.display()));
                } else {
                    files_processed += 1;
                }
            }
            Err(e) => errors.push(format!("{}: import error ({e})", path.display())),
        }
    }

    let inbox = triage
        .triage
        .pending_inbox(user.id())
        .await
        .map_err(|e| domain_error(&e))?;

    Ok(CsvScanResultDto {
        folder: folder_str,
        files_processed: u32::try_from(files_processed).unwrap_or(u32::MAX),
        imported: u32::try_from(imported).unwrap_or(u32::MAX),
        skipped_duplicates: u32::try_from(skipped_duplicates).unwrap_or(u32::MAX),
        skipped_before_cutover: u32::try_from(skipped_before_cutover).unwrap_or(u32::MAX),
        skipped_pending: u32::try_from(skipped_pending).unwrap_or(u32::MAX),
        pending_inbox_size: u32::try_from(inbox.len()).unwrap_or(u32::MAX),
        errors,
    })
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;

    #[test]
    fn validate_uploaded_csv_files_enforces_count_per_file_and_total_bounds() {
        assert!(validate_uploaded_csv_files(&[]).is_err());

        let valid = vec![UploadedCsvFileDto {
            filename: "bofa_dec.csv".to_owned(),
            content: "Date,Description,Amount\n12/02/2026,ShopRite,-45.00\n".to_owned(),
        }];
        assert!(validate_uploaded_csv_files(&valid).is_ok());

        let too_many: Vec<UploadedCsvFileDto> = (0..=MAX_UPLOAD_FILES)
            .map(|i| UploadedCsvFileDto {
                filename: format!("f{i}.csv"),
                content: "a".to_owned(),
            })
            .collect();
        assert!(validate_uploaded_csv_files(&too_many).is_err());

        let oversized_single = vec![UploadedCsvFileDto {
            filename: "huge.csv".to_owned(),
            content: "x".repeat(MAX_UPLOAD_FILE_BYTES + 1),
        }];
        assert!(validate_uploaded_csv_files(&oversized_single).is_err());

        // Three 4 MiB files are each <= 5 MiB, but together exceed 10 MiB total.
        let four_mib = "x".repeat(4 * 1024 * 1024);
        let oversized_total = vec![
            UploadedCsvFileDto {
                filename: "a.csv".to_owned(),
                content: four_mib.clone(),
            },
            UploadedCsvFileDto {
                filename: "b.csv".to_owned(),
                content: four_mib.clone(),
            },
            UploadedCsvFileDto {
                filename: "c.csv".to_owned(),
                content: four_mib,
            },
        ];
        assert!(validate_uploaded_csv_files(&oversized_total).is_err());
    }

    #[test]
    fn sanitize_upload_label_strips_paths_account_digits_and_truncates() {
        assert_eq!(sanitize_upload_label(""), "uploaded.csv");
        assert_eq!(sanitize_upload_label("   "), "uploaded.csv");
        let label = sanitize_upload_label("/Users/zach/Downloads/Checking_987654321.csv");
        assert!(!label.contains('/'));
        assert!(!label.contains("987654321"));
        assert_eq!(
            sanitize_upload_label("C:\\exports\\bofa_dec.csv"),
            "bofa_dec.csv"
        );
        let long_name = format!("{}.csv", "a".repeat(200));
        assert_eq!(sanitize_upload_label(&long_name).chars().count(), 120);
    }
}
