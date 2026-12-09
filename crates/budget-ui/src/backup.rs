//! Automated change-detected and manual dated Postgres backups (`BUDGET-AUTH-GATE-1`).
//!
//! Server-only (`#[cfg(feature = "server")]`). Runs a lightweight background
//! Tokio loop inside `budget-server` that checks a deterministic Postgres data
//! fingerprint every `BACKUP_INTERVAL_SECS` (default `300` = 5 minutes).
//!
//! - When no budget/portfolio/account data has changed since the last backup
//!   (tracked in memory AND persisted in `${BACKUP_DIR}/.last-backup-fingerprint`
//!   so server restarts do not create duplicate dumps), auto-backup does nothing.
//! - When data has changed—or when the user clicks **Back up now** on `/account`—
//!   it writes a standard Postgres custom-format dump atomically
//!   (`.tmp` -> `budget-tracker-YYYY-MM-DD_HH-MM-SSZ.dump`) into `BACKUP_DIR`
//!   (typically a Google Drive synced folder) and prunes older dumps beyond
//!   `BACKUP_KEEP_COUNT` (default `30`).
//! - Uses native `pg_dump` when available on `PATH`, and automatically falls back
//!   to `docker exec <PG_DOCKER_CONTAINER> pg_dump` when Postgres runs in Docker
//!   on macOS without Homebrew `libpq` installed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
use tokio::sync::{Mutex, RwLock};

/// Sidecar file storing the last backed-up DB fingerprint so restarts with no
/// intervening edits never trigger redundant dumps.
const FINGERPRINT_SIDECAR: &str = ".last-backup-fingerprint";
/// Default auto-backup check interval: 5 minutes.
const DEFAULT_INTERVAL_SECS: u64 = 300;
/// Default number of dated `.dump` snapshots retained.
const DEFAULT_KEEP_COUNT: usize = 30;
/// Default local Docker Postgres container name for `pg_dump` fallback.
const DEFAULT_DOCKER_CONTAINER: &str = "budget-local-pg";

/// Runtime configuration loaded from environment variables.
#[derive(Debug, Clone)]
pub struct BackupConfig {
    /// Target Postgres connection string (`DATABASE_URL`).
    pub database_url: String,
    /// Directory where dated `.dump` snapshots are written (`BACKUP_DIR`).
    pub backup_dir: PathBuf,
    /// Auto-backup polling interval in seconds (`BACKUP_INTERVAL_SECS`; `0` disables timer).
    pub interval_secs: u64,
    /// Maximum dated `.dump` files retained (`BACKUP_KEEP_COUNT`).
    pub keep_count: usize,
    /// Local Docker container name used when native `pg_dump` is absent.
    pub docker_container: String,
}

impl BackupConfig {
    /// Load backup configuration from environment variables with safe defaults.
    #[must_use]
    pub fn from_env(database_url: String) -> Self {
        let backup_dir = std::env::var("BACKUP_DIR")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .map_or_else(|| PathBuf::from("./backups"), PathBuf::from);
        let interval_secs = std::env::var("BACKUP_INTERVAL_SECS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_INTERVAL_SECS);
        let keep_count = std::env::var("BACKUP_KEEP_COUNT")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_KEEP_COUNT);
        let docker_container = std::env::var("PG_DOCKER_CONTAINER")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_DOCKER_CONTAINER.to_owned());

        Self {
            database_url,
            backup_dir,
            interval_secs,
            keep_count,
            docker_container,
        }
    }
}

/// Metadata for one dated backup file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFileEntry {
    /// Basename (e.g. `budget-tracker-2026-12-03_23-15-00Z.dump`).
    pub filename: String,
    /// File size in bytes.
    pub size_bytes: u64,
    /// Last-modified UTC timestamp (RFC 3339).
    pub modified_utc: String,
}

/// Outcome of a backup attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupRunOutcome {
    /// A new dated dump file was created and persisted.
    Created {
        /// Basename of the created dump.
        filename: String,
        /// Dump size in bytes.
        size_bytes: u64,
        /// UTC timestamp when created.
        created_at: String,
        /// Number of older backups pruned.
        pruned: usize,
    },
    /// Database fingerprint matched the last backup; no file was written.
    SkippedUnchanged,
}

/// Snapshot of runtime backup status exposed to `/account`.
#[derive(Debug, Clone)]
pub struct BackupSnapshotStatus {
    /// Destination backup folder path.
    pub backup_dir: String,
    /// Auto-backup check interval in seconds (`0` = disabled).
    pub interval_secs: u64,
    /// Maximum dated `.dump` snapshots retained.
    pub keep_count: usize,
    /// Timestamp of the last completed backup, if any.
    pub last_backup_at: Option<String>,
    /// Filename of the last completed backup, if any.
    pub last_filename: Option<String>,
    /// Size in bytes of the last completed backup, if any.
    pub last_size_bytes: Option<u64>,
    /// Timestamp of the last change-detection check, if any.
    pub last_checked_at: Option<String>,
    /// Human-readable status summary of the last run/check.
    pub last_outcome: String,
    /// Most recent error message, if any.
    pub last_error: Option<String>,
    /// Recent dated `.dump` files found in `backup_dir` (newest first, max 10).
    pub recent_files: Vec<BackupFileEntry>,
}

// Every field is a `last_*` observation from the most recent backup check; the shared
// prefix is the meaning, not noise.
#[allow(clippy::struct_field_names)]
#[derive(Debug, Default, Clone)]
struct BackupRuntimeState {
    last_fingerprint: Option<String>,
    last_backup_at: Option<String>,
    last_filename: Option<String>,
    last_size_bytes: Option<u64>,
    last_checked_at: Option<String>,
    last_outcome: Option<String>,
    last_error: Option<String>,
}

/// Server-wide manager for change-detected auto-backups and manual backups.
pub struct BackupManager {
    db: DatabaseConnection,
    config: BackupConfig,
    run_lock: Mutex<()>,
    state: RwLock<BackupRuntimeState>,
}

/// Axum `Extension` wrapper holding the shared [`BackupManager`].
#[derive(Clone)]
pub struct BackupState {
    /// Shared backup manager instance.
    pub manager: Arc<BackupManager>,
}

impl BackupState {
    /// Build a new `BackupState` around a dedicated `DatabaseConnection` and config.
    #[must_use]
    pub fn new(db: DatabaseConnection, config: BackupConfig) -> Self {
        Self {
            manager: Arc::new(BackupManager::new(db, config)),
        }
    }

    /// Extract `BackupState` from the current Dioxus server-function request.
    ///
    /// # Errors
    /// Returns HTTP 500 when the extension is absent (wiring fault).
    pub async fn extract() -> Result<Self, dioxus::prelude::ServerFnError> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        let Extension(state) = FullstackContext::extract::<Extension<Self>, _>()
            .await
            .map_err(|_| dioxus::prelude::ServerFnError::ServerError {
                message: "backup service unavailable (wiring fault)".to_owned(),
                code: 500,
                details: None,
            })?;
        Ok(state)
    }
}

impl BackupManager {
    /// Construct a manager using an independent `DatabaseConnection`.
    #[must_use]
    pub fn new(db: DatabaseConnection, config: BackupConfig) -> Self {
        let initial_fp = read_fingerprint_sidecar(&config.backup_dir);
        let initial_state = BackupRuntimeState {
            last_fingerprint: initial_fp,
            ..BackupRuntimeState::default()
        };
        Self {
            db,
            config,
            run_lock: Mutex::new(()),
            state: RwLock::new(initial_state),
        }
    }

    /// Spawn the background change-detected auto-backup loop when `interval_secs > 0`.
    pub fn spawn_background_loop(self: Arc<Self>) {
        if self.config.interval_secs == 0 {
            tracing::info!("Auto-backup timer disabled (BACKUP_INTERVAL_SECS=0)");
            return;
        }
        let interval_secs = self.config.interval_secs;
        let dir_display = self.config.backup_dir.display().to_string();
        tracing::info!(
            interval_secs,
            backup_dir = %dir_display,
            keep_count = self.config.keep_count,
            "Starting change-detected auto-backup background task"
        );
        tokio::spawn(async move {
            let period = Duration::from_secs(interval_secs);
            let start = tokio::time::Instant::now() + period;
            let mut ticker = tokio::time::interval_at(start, period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                match self.run_backup(false).await {
                    Ok(BackupRunOutcome::Created {
                        filename,
                        size_bytes,
                        pruned,
                        ..
                    }) => {
                        tracing::info!(
                            filename = %filename,
                            size_bytes,
                            pruned,
                            "Auto-backup completed after data change"
                        );
                    }
                    Ok(BackupRunOutcome::SkippedUnchanged) => {
                        tracing::debug!("Auto-backup skipped (no data changes since last backup)");
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "Auto-backup attempt failed");
                    }
                }
            }
        });
    }

    /// Run a backup. When `force == false`, skips writing if the DB data
    /// fingerprint has not changed since the last completed backup.
    ///
    /// # Errors
    /// Returns a human-readable error if the DB fingerprint query, `pg_dump`,
    /// or filesystem write fails.
    pub async fn run_backup(&self, force: bool) -> Result<BackupRunOutcome, String> {
        let _guard = self.run_lock.lock().await;
        let checked_at = Utc::now().to_rfc3339();

        let fingerprint = match self.compute_db_fingerprint().await {
            Ok(fp) => fp,
            Err(err) => {
                self.record_error(checked_at, err.clone()).await;
                return Err(err);
            }
        };

        if !force {
            let last_fp = {
                let guard = self.state.read().await;
                guard
                    .last_fingerprint
                    .clone()
                    .or_else(|| read_fingerprint_sidecar(&self.config.backup_dir))
            };
            if last_fp.as_deref() == Some(fingerprint.as_str()) {
                let mut guard = self.state.write().await;
                guard.last_checked_at = Some(checked_at);
                guard.last_error = None;
                if guard.last_outcome.is_none() {
                    guard.last_outcome =
                        Some("Up to date (no changes since last backup)".to_owned());
                }
                return Ok(BackupRunOutcome::SkippedUnchanged);
            }
        }

        let now = Utc::now();
        let filename = format_backup_filename(now);
        let result = execute_pg_dump(&self.config, &filename).await;

        match result {
            Ok(size_bytes) => {
                if let Err(err) = write_fingerprint_sidecar(&self.config.backup_dir, &fingerprint) {
                    tracing::warn!(error = %err, "Failed to persist backup fingerprint sidecar");
                }
                let pruned = prune_old_backups(&self.config.backup_dir, self.config.keep_count);
                let created_at = now.to_rfc3339();
                let mut guard = self.state.write().await;
                guard.last_fingerprint = Some(fingerprint);
                guard.last_backup_at = Some(created_at.clone());
                guard.last_filename = Some(filename.clone());
                guard.last_size_bytes = Some(size_bytes);
                guard.last_checked_at = Some(checked_at);
                guard.last_outcome = Some(if force {
                    format!("Manual backup saved ({filename})")
                } else {
                    format!("Auto-backup saved ({filename})")
                });
                guard.last_error = None;
                Ok(BackupRunOutcome::Created {
                    filename,
                    size_bytes,
                    created_at,
                    pruned,
                })
            }
            Err(err) => {
                self.record_error(checked_at, err.clone()).await;
                Err(err)
            }
        }
    }

    /// Return current backup configuration, latest runtime state, and recent files.
    pub async fn status(&self) -> BackupSnapshotStatus {
        let guard = self.state.read().await;
        let recent_files = list_recent_backup_files(&self.config.backup_dir, 10);

        let last_backup_at = guard
            .last_backup_at
            .clone()
            .or_else(|| recent_files.first().map(|f| f.modified_utc.clone()));
        let last_filename = guard
            .last_filename
            .clone()
            .or_else(|| recent_files.first().map(|f| f.filename.clone()));
        let last_size_bytes = guard
            .last_size_bytes
            .or_else(|| recent_files.first().map(|f| f.size_bytes));
        let last_outcome = guard.last_outcome.clone().unwrap_or_else(|| {
            if recent_files.is_empty() {
                "No backups created yet".to_owned()
            } else {
                "Waiting for next change check".to_owned()
            }
        });

        BackupSnapshotStatus {
            backup_dir: self.config.backup_dir.display().to_string(),
            interval_secs: self.config.interval_secs,
            keep_count: self.config.keep_count,
            last_backup_at,
            last_filename,
            last_size_bytes,
            last_checked_at: guard.last_checked_at.clone(),
            last_outcome,
            last_error: guard.last_error.clone(),
            recent_files,
        }
    }

    async fn record_error(&self, checked_at: String, err: String) {
        let mut guard = self.state.write().await;
        guard.last_checked_at = Some(checked_at);
        guard.last_error = Some(err);
    }

    /// Compute a deterministic MD5 digest across all user-data tables so any
    /// insert, update, or delete is detected across restarts without counting
    /// ephemeral login sessions (`tower_sessions`) or ticker caches.
    async fn compute_db_fingerprint(&self) -> Result<String, String> {
        let stmt = Statement::from_string(DatabaseBackend::Postgres, DB_FINGERPRINT_SQL.to_owned());
        let row = self
            .db
            .query_one(stmt)
            .await
            .map_err(|e| format!("computing DB change fingerprint failed: {e}"))?
            .ok_or_else(|| "DB change fingerprint query returned no row".to_owned())?;
        row.try_get::<String>("", "fp")
            .map_err(|e| format!("reading DB change fingerprint failed: {e}"))
    }
}

/// Deterministic content digest over every user-owned budget & portfolio table.
/// Excludes `tower_sessions` (auth logins shouldn't trigger backups) and
/// `dividend_events` (global ticker cache).
const DB_FINGERPRINT_SQL: &str = r"
SELECT md5(concat_ws('||',
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM users t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM budgets t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM categories t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM months t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM transactions t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM funds t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM repayment_obligations t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM paycheck_config t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM accounts t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM cash_balances t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM positions t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM review_runs t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM drip_applications t),
    (SELECT count(*)::text || ':' || coalesce(md5(string_agg(row_to_json(t)::text, '|' ORDER BY t.id::text)), '0') FROM webauthn_credentials t)
)) AS fp
";

/// Format a human-readable, chronologically sortable dated backup filename.
#[must_use]
pub fn format_backup_filename(now: DateTime<Utc>) -> String {
    format!("budget-tracker-{}.dump", now.format("%Y-%m-%d_%H-%M-%SZ"))
}

/// Rewrite a host-bound Docker port URL (`localhost:5439` / `127.0.0.1:5439`) to
/// Postgres's internal port (`localhost:5432`) for `docker exec <container> pg_dump`.
#[must_use]
pub fn rewrite_url_for_docker_container(database_url: &str) -> String {
    let Some(at_idx) = database_url.find('@') else {
        return database_url.to_owned();
    };
    let prefix = &database_url[..=at_idx];
    let rest = &database_url[at_idx + 1..];
    let Some(slash_idx) = rest.find('/') else {
        return database_url.to_owned();
    };
    let host_port = &rest[..slash_idx];
    let db_part = &rest[slash_idx..];

    let is_local = host_port == "localhost"
        || host_port == "127.0.0.1"
        || host_port.starts_with("localhost:")
        || host_port.starts_with("127.0.0.1:");
    if is_local {
        format!("{prefix}localhost:5432{db_part}")
    } else {
        database_url.to_owned()
    }
}

/// Execute `pg_dump` (native binary or `docker exec` fallback) atomically into
/// `backup_dir/filename` via a `.tmp` staging file so cloud sync folders never
/// upload a half-written dump.
async fn execute_pg_dump(config: &BackupConfig, filename: &str) -> Result<u64, String> {
    tokio::fs::create_dir_all(&config.backup_dir)
        .await
        .map_err(|e| {
            format!(
                "creating backup directory {}: {e}",
                config.backup_dir.display()
            )
        })?;

    let final_path = config.backup_dir.join(filename);
    let tmp_path = config.backup_dir.join(format!(".{filename}.tmp"));

    let native_attempt = tokio::process::Command::new("pg_dump")
        .args(["--format=custom", "--no-owner", "--no-privileges", "--file"])
        .arg(&tmp_path)
        .arg(&config.database_url)
        .output()
        .await;

    let bytes_written = match native_attempt {
        Ok(out) if out.status.success() => tokio::fs::metadata(&tmp_path)
            .await
            .map(|m| m.len())
            .map_err(|e| format!("reading backup file size: {e}"))?,
        Ok(out) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(format!("pg_dump failed: {stderr}"));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            run_docker_pg_dump(config, &tmp_path).await?
        }
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(format!("failed to start pg_dump: {err}"));
        }
    };

    if bytes_written == 0 {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err("pg_dump produced an empty backup file".to_owned());
    }

    tokio::fs::rename(&tmp_path, &final_path)
        .await
        .map_err(|e| format!("finalising backup file {}: {e}", final_path.display()))?;

    Ok(bytes_written)
}

async fn run_docker_pg_dump(config: &BackupConfig, tmp_path: &Path) -> Result<u64, String> {
    let container_url = rewrite_url_for_docker_container(&config.database_url);
    let out = tokio::process::Command::new("docker")
        .args([
            "exec",
            &config.docker_container,
            "pg_dump",
            "--format=custom",
            "--no-owner",
            "--no-privileges",
            &container_url,
        ])
        .output()
        .await
        .map_err(|e| {
            format!(
                "pg_dump not found on PATH and docker exec '{}' failed to start: {e}",
                config.docker_container
            )
        })?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!(
            "docker exec '{}' pg_dump failed: {stderr}",
            config.docker_container
        ));
    }

    let len = u64::try_from(out.stdout.len()).unwrap_or(0);
    tokio::fs::write(tmp_path, &out.stdout)
        .await
        .map_err(|e| format!("writing backup staging file: {e}"))?;
    Ok(len)
}

fn read_fingerprint_sidecar(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join(FINGERPRINT_SIDECAR)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn write_fingerprint_sidecar(dir: &Path, fingerprint: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(FINGERPRINT_SIDECAR), format!("{fingerprint}\n"))
        .map_err(|e| e.to_string())
}

/// List dated `budget-tracker-*.dump` files in `dir`, newest first.
#[must_use]
// The dumps are written by this app with a lowercase `.dump` extension, so the exact
// (case-sensitive) match is intended.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub fn list_recent_backup_files(dir: &Path, limit: usize) -> Vec<BackupFileEntry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<BackupFileEntry> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("budget-tracker-") && name.ends_with(".dump")) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified_utc = meta
                .modified()
                .ok()
                .map(DateTime::<Utc>::from)
                .map_or_else(String::new, |dt| dt.to_rfc3339());
            Some(BackupFileEntry {
                filename: name,
                size_bytes: meta.len(),
                modified_utc,
            })
        })
        .collect();

    // Filenames contain ISO UTC timestamps, so reverse-lexicographical order is
    // newest-first and deterministic even when mtimes share the same second.
    files.sort_by(|a, b| b.filename.cmp(&a.filename));
    files.truncate(limit);
    files
}

/// Remove oldest `budget-tracker-*.dump` files in `dir` beyond `keep_count`.
/// Never removes `.last-backup-fingerprint` or unrelated files.
#[must_use]
pub fn prune_old_backups(dir: &Path, keep_count: usize) -> usize {
    if keep_count == 0 {
        return 0;
    }
    let all = list_recent_backup_files(dir, usize::MAX);
    let mut pruned = 0usize;
    for entry in all.into_iter().skip(keep_count) {
        if std::fs::remove_file(dir.join(&entry.filename)).is_ok() {
            pruned += 1;
        }
    }
    pruned
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use chrono::TimeZone;

    #[test]
    fn format_backup_filename_is_dated_and_sortable() {
        let t1 = Utc.with_ymd_and_hms(2026, 12, 3, 23, 15, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 12, 4, 0, 5, 12).unwrap();
        let f1 = format_backup_filename(t1);
        let f2 = format_backup_filename(t2);
        assert_eq!(f1, "budget-tracker-2026-12-03_23-15-00Z.dump");
        assert_eq!(f2, "budget-tracker-2026-12-04_00-05-12Z.dump");
        assert!(f2 > f1);
    }

    #[test]
    fn rewrite_url_for_docker_rewrites_local_host_port_only() {
        assert_eq!(
            rewrite_url_for_docker_container(
                "postgres://budget:localpass@localhost:5439/budget_prod"
            ),
            "postgres://budget:localpass@localhost:5432/budget_prod"
        );
        assert_eq!(
            rewrite_url_for_docker_container(
                "postgres://budget:localpass@127.0.0.1:5439/budget_prod?sslmode=disable"
            ),
            "postgres://budget:localpass@localhost:5432/budget_prod?sslmode=disable"
        );
        let remote = "postgres://user:pass@ep-cool-123.us-east-2.aws.neon.tech:5432/neondb";
        assert_eq!(rewrite_url_for_docker_container(remote), remote);
    }

    #[test]
    fn prune_old_backups_keeps_newest_and_preserves_sidecar() {
        let dir = std::env::temp_dir().join(format!("budget_backup_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        for name in [
            "budget-tracker-2026-12-01_10-00-00Z.dump",
            "budget-tracker-2026-12-02_10-00-00Z.dump",
            "budget-tracker-2026-12-03_10-00-00Z.dump",
            "budget-tracker-2026-12-04_10-00-00Z.dump",
        ] {
            std::fs::write(dir.join(name), b"PGDMP-test").unwrap();
        }
        write_fingerprint_sidecar(&dir, "abc123").unwrap();
        std::fs::write(dir.join("notes.txt"), b"keep me").unwrap();

        let pruned = prune_old_backups(&dir, 2);
        assert_eq!(pruned, 2);

        let remaining = list_recent_backup_files(&dir, 10);
        let names: Vec<&str> = remaining.iter().map(|e| e.filename.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "budget-tracker-2026-12-04_10-00-00Z.dump",
                "budget-tracker-2026-12-03_10-00-00Z.dump",
            ]
        );
        assert_eq!(read_fingerprint_sidecar(&dir).as_deref(), Some("abc123"));
        assert!(dir.join("notes.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
