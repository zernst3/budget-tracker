//! External aggregator sync health & balance-drift domain primitives
//! (`RUST-DOMAIN-1..7`, `BUDGET-MONEY-1`, `ARCH-EXACT-DECIMALS-1`,
//! `ARCH-UTC-TIMESTAMPS-1`, `ARCH-REPO-PER-AGGREGATE-1`).
//!
//! Pure, WASM-clean business rules for Lunch Money API v2 and `SnapTrade`
//! connection monitoring, 5-day silent-stall detection, and exact-Decimal
//! Morgan Stanley balance-drift alerting (> 1% or > $50).

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::error::RepositoryError;
use crate::ids::UserId;
use crate::money::Money;
use crate::uow::UnitOfWork;

/// Silent-stall window: an account marked `active` whose last successful sync
/// is older than 5 days is treated as stalled/degraded.
pub const STALE_SYNC_DAYS: i64 = 5;

/// Balance-drift dollar threshold ($50 exact Decimal, `BUDGET-MONEY-1`).
pub const DRIFT_USD_THRESHOLD: Decimal = Decimal::from_parts(50, 0, 0, false, 0);

/// Balance-drift percentage threshold (1% = 0.01 exact Decimal).
pub const DRIFT_PCT_THRESHOLD: Decimal = Decimal::from_parts(1, 0, 0, false, 2);

/// Typed newtype identifier for an `external_sync_connections` row (`RUST-DOMAIN-2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExternalSyncConnectionId(Uuid);

impl ExternalSyncConnectionId {
    /// Generate a fresh v4 identifier.
    #[must_use]
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }

    /// Unwrap the underlying UUID at persistence boundaries.
    #[must_use]
    pub const fn value(self) -> Uuid {
        self.0
    }
}

impl From<Uuid> for ExternalSyncConnectionId {
    fn from(id: Uuid) -> Self {
        Self(id)
    }
}

/// Supported external financial data providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternalSyncProvider {
    /// Lunch Money API v2 (bank/card transactions + Plaid account health & balances).
    LunchMoney,
    /// `SnapTrade` Personal API (brokerage holdings for Fidelity & Schwab).
    SnapTrade,
}

impl ExternalSyncProvider {
    /// Stable storage & wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LunchMoney => "lunch_money",
            Self::SnapTrade => "snaptrade",
        }
    }

    /// Parse from storage text.
    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lunch_money" => Some(Self::LunchMoney),
            "snaptrade" => Some(Self::SnapTrade),
            _ => None,
        }
    }
}

/// Connection health state reported by the external provider or stall detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalConnectionStatus {
    /// Connection is healthy and syncing.
    Active,
    /// Institution requires re-authentication / MFA relink.
    Relink,
    /// Provider reported a connection or institution error.
    Error,
    /// Account no longer found at institution.
    NotFound,
    /// Institution or account type is not supported by provider.
    NotSupported,
    /// Provider reports active, but no sync has succeeded in > 5 days.
    Stalled,
}

impl ExternalConnectionStatus {
    /// Stable storage & wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Relink => "relink",
            Self::Error => "error",
            Self::NotFound => "not_found",
            Self::NotSupported => "not_supported",
            Self::Stalled => "stalled",
        }
    }

    /// Parse provider status strings (including Lunch Money Plaid statuses).
    #[must_use]
    pub fn from_provider_status(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" | "synced" | "ok" | "healthy" => Self::Active,
            "relink" | "login_required" | "item_login_required" => Self::Relink,
            "not found" | "not_found" => Self::NotFound,
            "not supported" | "not_supported" => Self::NotSupported,
            "stalled" => Self::Stalled,
            _ => Self::Error,
        }
    }
}

/// Persisted health and reported balance of one externally synced account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSyncConnection {
    /// Stable primary key.
    pub id: ExternalSyncConnectionId,
    /// Owning user.
    pub user_id: UserId,
    /// External provider (`lunch_money` | `snaptrade`).
    pub provider: ExternalSyncProvider,
    /// Provider's account identifier.
    pub external_account_id: String,
    /// Institution name (e.g. `"Morgan Stanley Online"`, `"Bank of America"`).
    pub institution_name: String,
    /// Sanitized account display label (raw account numbers stripped).
    pub account_label: String,
    /// Account type (`"checking"`, `"savings"`, `"credit"`, `"investment"`, `"other"`).
    pub account_type: String,
    /// Reported connection status.
    pub status: ExternalConnectionStatus,
    /// Latest total balance reported by the provider (exact `Money`, `BUDGET-MONEY-1`).
    pub reported_balance: Option<Money>,
    /// Timestamp of the last successful upstream sync (`ARCH-UTC-TIMESTAMPS-1`).
    pub last_synced_at: Option<DateTime<Utc>>,
    /// Timestamp when our app last polled this connection.
    pub last_checked_at: DateTime<Utc>,
    /// Optional provider error detail.
    pub error_message: Option<String>,
}

impl ExternalSyncConnection {
    /// Effective status at `now`, promoting `Active` to `Stalled` when
    /// `last_synced_at` is older than [`STALE_SYNC_DAYS`] (5 days).
    #[must_use]
    pub fn effective_status_at(&self, now: DateTime<Utc>) -> ExternalConnectionStatus {
        if self.status != ExternalConnectionStatus::Active {
            return self.status;
        }
        if let Some(last) = self.last_synced_at
            && now - last > Duration::days(STALE_SYNC_DAYS)
        {
            return ExternalConnectionStatus::Stalled;
        }
        ExternalConnectionStatus::Active
    }

    /// `true` when the connection is dropped, errored, or silently stalled (> 5 days).
    #[must_use]
    pub fn is_degraded_at(&self, now: DateTime<Utc>) -> bool {
        self.effective_status_at(now) != ExternalConnectionStatus::Active
    }
}

/// Exact-Decimal balance-drift comparison between local live-priced holdings +
/// cash and an external provider's reported total balance (`BUDGET-MONEY-1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceDriftAssessment {
    /// Local live-priced positions + cash total.
    pub local_total: Money,
    /// Provider-reported total account balance.
    pub reported_total: Money,
    /// Absolute dollar difference `|local_total - reported_total|`.
    pub drift_usd: Money,
    /// Relative drift percentage (e.g. `2.45` means `2.45%`), `None` if reported is `$0`.
    pub drift_pct: Option<Decimal>,
    /// `true` when `drift_usd > $50` OR `drift_pct > 1%`.
    pub alerts: bool,
}

/// Evaluate whether local live-priced holdings + cash drifted beyond **1% or $50**
/// from the externally reported balance (exact `Decimal`, never floats).
#[must_use]
pub fn evaluate_balance_drift(local_total: Money, reported_total: Money) -> BalanceDriftAssessment {
    let local = local_total.as_decimal();
    let reported = reported_total.as_decimal();
    let abs_diff = (local - reported).abs();
    let denom = reported.abs();
    let (drift_pct, exceeds_pct) = if denom > Decimal::ZERO {
        let ratio = abs_diff / denom;
        let pct_100 = (ratio * Decimal::from(100)).round_dp(2);
        (Some(pct_100), ratio > DRIFT_PCT_THRESHOLD)
    } else {
        (None, abs_diff > Decimal::ZERO)
    };
    let exceeds_usd = abs_diff > DRIFT_USD_THRESHOLD;
    BalanceDriftAssessment {
        local_total,
        reported_total,
        drift_usd: Money::from_decimal(abs_diff.round_dp(2)),
        drift_pct,
        alerts: exceeds_usd || exceeds_pct,
    }
}

/// Repository abstraction for `external_sync_connections` (`ARCH-REPO-PER-AGGREGATE-1`).
#[async_trait]
pub trait ExternalSyncConnectionRepository: Send + Sync {
    /// Load all externally synced account health rows for `user_id`.
    async fn list_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Vec<ExternalSyncConnection>, RepositoryError>;

    /// Upsert a batch of connection health snapshots atomically.
    async fn upsert_many(
        &self,
        connections: &[ExternalSyncConnection],
        uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError>;
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn sample_conn(
        status: ExternalConnectionStatus,
        last_synced: Option<DateTime<Utc>>,
    ) -> ExternalSyncConnection {
        ExternalSyncConnection {
            id: ExternalSyncConnectionId::generate(),
            user_id: UserId::generate(),
            provider: ExternalSyncProvider::LunchMoney,
            external_account_id: "lm-ms-1".to_owned(),
            institution_name: "Morgan Stanley Online".to_owned(),
            account_label: "Morgan Stanley".to_owned(),
            account_type: "investment".to_owned(),
            status,
            reported_balance: Some(Money::from_decimal(Decimal::from(50_000))),
            last_synced_at: last_synced,
            last_checked_at: Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap(),
            error_message: None,
        }
    }

    #[test]
    fn detects_dropped_statuses_and_five_day_silent_stall() {
        let now = Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap();

        let fresh = sample_conn(
            ExternalConnectionStatus::Active,
            Some(now - Duration::days(2)),
        );
        assert!(!fresh.is_degraded_at(now));
        assert_eq!(
            fresh.effective_status_at(now),
            ExternalConnectionStatus::Active
        );

        let stalled = sample_conn(
            ExternalConnectionStatus::Active,
            Some(now - Duration::days(6)),
        );
        assert!(stalled.is_degraded_at(now));
        assert_eq!(
            stalled.effective_status_at(now),
            ExternalConnectionStatus::Stalled
        );

        let relink = sample_conn(ExternalConnectionStatus::Relink, Some(now));
        assert!(relink.is_degraded_at(now));
        assert_eq!(
            relink.effective_status_at(now),
            ExternalConnectionStatus::Relink
        );
    }

    #[test]
    fn balance_drift_alerts_above_one_percent_or_fifty_dollars() {
        // $10,000 reported vs $10,040 local -> $40 (0.40%) -> no alert.
        let ok = evaluate_balance_drift(
            Money::from_decimal(Decimal::from(10_040)),
            Money::from_decimal(Decimal::from(10_000)),
        );
        assert!(!ok.alerts);
        assert_eq!(ok.drift_usd.as_decimal(), Decimal::from(40));
        assert_eq!(ok.drift_pct, Some(Decimal::new(40, 2)));

        // $100,000 reported vs $100,060 local -> $60 (> $50 even though 0.06% < 1%) -> ALERTS!
        let over_usd = evaluate_balance_drift(
            Money::from_decimal(Decimal::from(100_060)),
            Money::from_decimal(Decimal::from(100_000)),
        );
        assert!(over_usd.alerts);

        // $2,000 reported vs $2,030 local -> $30 (< $50) but 1.50% (> 1%) -> ALERTS!
        let over_pct = evaluate_balance_drift(
            Money::from_decimal(Decimal::from(2_030)),
            Money::from_decimal(Decimal::from(2_000)),
        );
        assert!(over_pct.alerts);
        assert_eq!(over_pct.drift_pct, Some(Decimal::new(150, 2)));
    }
}
