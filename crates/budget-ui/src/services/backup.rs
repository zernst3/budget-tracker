//! Data backup status and manual-backup server functions (`BUDGET-AUTH-GATE-1`).
//!
//! Exposes the local change-detected auto-backup manager to the Settings
//! (`/account`) screen so the user can inspect dated snapshots and trigger an
//! immediate backup with one click.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// One dated Postgres backup snapshot stored in `BACKUP_DIR` (e.g. Google Drive).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupFileDto {
    /// Human-readable dated filename (`budget-tracker-YYYY-MM-DD_HH-MM-SSZ.dump`).
    pub filename: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Last-modified UTC timestamp (RFC 3339).
    pub modified_utc: String,
}

/// Live backup status displayed on `/account`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupStatusDto {
    /// Configured backup directory (`BACKUP_DIR`).
    pub backup_dir: String,
    /// Auto-backup check cadence in seconds (`0` = disabled).
    pub interval_secs: u64,
    /// Maximum dated `.dump` snapshots kept.
    pub keep_count: usize,
    /// Timestamp of the last completed backup, if any.
    pub last_backup_at: Option<String>,
    /// Basename of the latest backup file, if any.
    pub last_filename: Option<String>,
    /// Size in bytes of the latest backup file, if any.
    pub last_size_bytes: Option<u64>,
    /// Timestamp of the last change check, if any.
    pub last_checked_at: Option<String>,
    /// Human-readable status summary of the last check or backup.
    pub last_outcome: String,
    /// Last error message, if any.
    pub last_error: Option<String>,
    /// Up to 10 most recent dated snapshots (newest first).
    pub recent_files: Vec<BackupFileDto>,
}

/// Outcome of clicking **Back up now** on `/account`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualBackupResultDto {
    /// Basename of the newly created dated dump.
    pub filename: String,
    /// Dump size in bytes.
    pub size_bytes: u64,
    /// UTC timestamp when created.
    pub created_at: String,
    /// Number of older snapshots pruned beyond `keep_count`.
    pub pruned: usize,
}

/// Fetch current auto-backup status and recent dated backup files
/// (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 500 if backup state is unavailable.
#[allow(clippy::unused_async)]
#[server]
pub async fn get_backup_status() -> Result<BackupStatusDto, dioxus::prelude::ServerFnError> {
    use crate::backup::BackupState;
    use crate::services::gate::require_authed_user;

    let _user = require_authed_user().await?;
    let state = BackupState::extract().await?;
    let snap = state.manager.status().await;

    Ok(BackupStatusDto {
        backup_dir: snap.backup_dir,
        interval_secs: snap.interval_secs,
        keep_count: snap.keep_count,
        last_backup_at: snap.last_backup_at,
        last_filename: snap.last_filename,
        last_size_bytes: snap.last_size_bytes,
        last_checked_at: snap.last_checked_at,
        last_outcome: snap.last_outcome,
        last_error: snap.last_error,
        recent_files: snap
            .recent_files
            .into_iter()
            .map(|f| BackupFileDto {
                filename: f.filename,
                size_bytes: f.size_bytes,
                modified_utc: f.modified_utc,
            })
            .collect(),
    })
}

/// Trigger an immediate dated backup regardless of whether data has changed
/// (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 500 if `pg_dump` or disk write fails.
#[allow(clippy::unused_async)]
#[server]
pub async fn trigger_manual_backup() -> Result<ManualBackupResultDto, dioxus::prelude::ServerFnError>
{
    use crate::backup::{BackupRunOutcome, BackupState};
    use crate::services::gate::require_authed_user;

    let _user = require_authed_user().await?;
    let state = BackupState::extract().await?;
    match state.manager.run_backup(true).await {
        Ok(BackupRunOutcome::Created {
            filename,
            size_bytes,
            created_at,
            pruned,
        }) => Ok(ManualBackupResultDto {
            filename,
            size_bytes,
            created_at,
            pruned,
        }),
        Ok(BackupRunOutcome::SkippedUnchanged) => {
            Err(dioxus::prelude::ServerFnError::ServerError {
                message: "manual backup unexpectedly skipped".to_owned(),
                code: 500,
                details: None,
            })
        }
        Err(err) => Err(dioxus::prelude::ServerFnError::ServerError {
            message: err,
            code: 500,
            details: None,
        }),
    }
}
