//! The daily account value snapshot (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §6,
//! stage 2).
//!
//! ## When it runs
//!
//! No timer. Production runs one always-on replica against a Neon database
//! that must be able to sleep, so a frequent background loop would keep the
//! database awake for nothing. Instead the snapshot PIGGY-BACKS on the
//! portfolio view: every time the app has priced the portfolio for the owner,
//! it hands the priced snapshot to [`AccountSnapshotService::record_daily`],
//! which saves at most one value per account per day:
//!
//! 1. an in-memory guard remembers the last day recorded per user, so every
//!    later call that day returns at once with no database work at all;
//! 2. after a restart the guard is empty, so one cheap indexed probe
//!    ([`AccountSnapshotRepository::any_on`]) checks whether today is already
//!    stored;
//! 3. only then are the accounts listed and every account's value inserted in
//!    ONE statement, with `ON CONFLICT DO NOTHING` on `(user, label, day)`, so
//!    two concurrent first visits cannot double-write either.
//!
//! The cost: a day nobody opens the portfolio has no snapshot. The value saved
//! is the first one priced that day, labeled with its basis and `captured_at`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::America::New_York;

use budget_domain::account_snapshot::{
    AccountSnapshotRepository, AccountValueSnapshot, account_for_label, account_values,
};
use budget_domain::ids::{AccountValueSnapshotId, UserId};
use budget_domain::portfolio::PortfolioSnapshot;
use budget_domain::repositories::PlaidItemRepository;

use crate::error::ServiceError;

/// The calendar day of `now` in the home timezone (`America/New_York`), the
/// day boundary the ledger uses (`ARCH-UTC-TIMESTAMPS-1`: stored UTC, dated
/// in the home timezone).
#[must_use]
pub fn home_date(now: DateTime<Utc>) -> NaiveDate {
    now.with_timezone(&New_York).date_naive()
}

/// What one [`AccountSnapshotService::record_daily`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotOutcome {
    /// This process already recorded `date` for the user: no database work.
    AlreadyRecordedInMemory,
    /// The database already holds a snapshot dated `date`: nothing written.
    AlreadyStored,
    /// Rows were inserted (possibly 0 if a concurrent call won the race).
    Inserted(u64),
}

/// Saves one value per account per day.
pub struct AccountSnapshotService {
    snapshots: Arc<dyn AccountSnapshotRepository>,
    accounts: Arc<dyn PlaidItemRepository>,
    /// Last day recorded per user, in this process.
    recorded: Mutex<HashMap<UserId, NaiveDate>>,
}

impl AccountSnapshotService {
    /// Wire the service.
    #[must_use]
    pub fn new(
        snapshots: Arc<dyn AccountSnapshotRepository>,
        accounts: Arc<dyn PlaidItemRepository>,
    ) -> Self {
        Self {
            snapshots,
            accounts,
            recorded: Mutex::new(HashMap::new()),
        }
    }

    /// Whether this process has already recorded `date` for `user_id`.
    #[must_use]
    pub fn recorded_today(&self, user_id: UserId, date: NaiveDate) -> bool {
        self.recorded
            .lock()
            .is_ok_and(|m| m.get(&user_id) == Some(&date))
    }

    fn mark_recorded(&self, user_id: UserId, date: NaiveDate) {
        if let Ok(mut m) = self.recorded.lock() {
            m.insert(user_id, date);
        }
    }

    /// Save today's value of every account in `snapshot`, once per day.
    /// The day is `snapshot.captured_at` in the home timezone.
    ///
    /// # Errors
    /// [`ServiceError`] on a persistence failure; the in-memory guard is then
    /// left unset so the next call tries again.
    pub async fn record_daily(
        &self,
        snapshot: &PortfolioSnapshot,
    ) -> Result<SnapshotOutcome, ServiceError> {
        let user_id = snapshot.user_id;
        let date = home_date(snapshot.captured_at);
        if self.recorded_today(user_id, date) {
            return Ok(SnapshotOutcome::AlreadyRecordedInMemory);
        }
        if self.snapshots.any_on(user_id, date).await? {
            self.mark_recorded(user_id, date);
            return Ok(SnapshotOutcome::AlreadyStored);
        }
        let values = account_values(snapshot);
        if values.is_empty() {
            // Nothing to record; do not mark the day, so holdings added later
            // today are still captured.
            return Ok(SnapshotOutcome::Inserted(0));
        }
        let accounts = self.accounts.list_accounts(user_id).await?;
        let rows: Vec<AccountValueSnapshot> = values
            .into_iter()
            .map(|v| AccountValueSnapshot {
                id: AccountValueSnapshotId::generate(),
                user_id,
                account_id: account_for_label(&v.account_label, &accounts).map(|a| a.id),
                account_label: v.account_label,
                snapshot_date: date,
                value: v.value,
                value_basis: v.basis,
                captured_at: snapshot.captured_at,
            })
            .collect();
        let inserted = self.snapshots.insert_missing(&rows).await?;
        self.mark_recorded(user_id, date);
        Ok(SnapshotOutcome::Inserted(inserted))
    }
}

#[cfg(test)]
mod tests;
