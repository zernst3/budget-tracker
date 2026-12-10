//! The spreadsheet backup download (backlog item 10, `BUDGET-AUTH-GATE-1`).
//!
//! `GET /api/export/backup.xlsx` returns the signed-in user's data as one
//! `.xlsx` workbook, one sheet per table (see
//! `budget_infrastructure::repositories::data_export` for what is exported and
//! what is left out). It is a server function (`RUST-DIOXUS-9`) declared with
//! `#[get]` so the page can link to it directly: the browser downloads the file
//! itself, with no JavaScript bridge and no base64 copy of the workbook in the
//! page. Unlike the `pg_dump` "Back up now", it needs no tools in the server
//! image, so it works in the cloud deployment.
//!
//! The `/api` prefix keeps the service worker from caching the response
//! (`static/service-worker.js`), and the response also says `no-store`.

use dioxus::prelude::*;

/// The path the download link points at (the server function's route).
pub const BACKUP_XLSX_PATH: &str = "/api/export/backup.xlsx";

/// The `.xlsx` media type.
#[cfg(feature = "server")]
const XLSX_CONTENT_TYPE: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

/// Server state for the download: the export repository.
#[cfg(feature = "server")]
#[derive(Clone)]
pub struct DataExportState {
    /// Reads the user's tables for the backup.
    pub export: std::sync::Arc<dyn budget_domain::data_export::DataExportRepository>,
}

#[cfg(feature = "server")]
impl DataExportState {
    /// Wire the state over its own connection pool.
    #[must_use]
    pub fn from_connection(db: sea_orm::DatabaseConnection) -> Self {
        Self {
            export: std::sync::Arc::new(budget_infrastructure::PostgresDataExportRepository::new(
                db,
            )),
        }
    }

    /// Extract the state from the current server-function request.
    ///
    /// # Errors
    /// HTTP 500 when the extension is absent (a wiring fault in `server.rs`).
    pub async fn extract() -> Result<Self, ServerFnError> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        let Extension(state) = FullstackContext::extract::<Extension<Self>, _>()
            .await
            .map_err(|_| server_error("spreadsheet export unavailable (wiring fault)"))?;
        Ok(state)
    }
}

#[cfg(feature = "server")]
fn server_error(message: &str) -> ServerFnError {
    ServerFnError::ServerError {
        message: message.to_owned(),
        code: 500,
        details: None,
    }
}

/// Download the signed-in user's data as `budget-backup-YYYY-MM-DD.xlsx`
/// (the date in the home timezone, D2).
///
/// # Errors
/// HTTP 401 without a valid session (no data is read); HTTP 500 when reading
/// the data or writing the workbook fails.
#[get("/api/export/backup.xlsx")]
pub async fn download_backup_xlsx() -> Result<dioxus::fullstack::response::Response, ServerFnError>
{
    use dioxus::fullstack::axum::body::Body;
    use dioxus::fullstack::http::header;

    use budget_infrastructure::xlsx_export::{backup_filename, render_backup_workbook};

    use crate::services::gate::require_authed_user;

    // GATE FIRST: nothing is read before this succeeds (BUDGET-AUTH-GATE-1).
    let user = require_authed_user().await?;
    let state = DataExportState::extract().await?;

    let sheets = state
        .export
        .export_user_tables(user.id())
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "spreadsheet backup: reading the data failed");
            server_error("could not read your data for the backup")
        })?;

    // Writing the workbook is CPU work: keep it off the async workers
    // (RUST-DOMAIN-5: no blocking inside async code).
    let bytes = tokio::task::spawn_blocking(move || render_backup_workbook(&sheets))
        .await
        .map_err(|_| server_error("the backup writer stopped unexpectedly"))?
        .map_err(|e| {
            tracing::error!(error = %e, "spreadsheet backup: writing the workbook failed");
            server_error("could not write the backup workbook")
        })?;

    let today = chrono::Utc::now()
        .with_timezone(&chrono_tz::America::New_York)
        .date_naive();
    let filename = backup_filename(today);
    tracing::info!(bytes = bytes.len(), "spreadsheet backup downloaded");

    dioxus::fullstack::response::Response::builder()
        .header(header::CONTENT_TYPE, XLSX_CONTENT_TYPE)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(bytes))
        .map_err(|_| server_error("could not build the download response"))
}
