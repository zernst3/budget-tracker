//! The ledger side of the email worker: the three things it needs from the
//! budget, behind a narrow port so the worker is tested without the whole
//! month-view state (`docs/AMAZON_EMAIL_INGEST.md`).

use async_trait::async_trait;
use chrono::NaiveDate;

use budget_domain::ids::{MonthId, UserId};
use budget_domain::transaction::Transaction;

use crate::server_state::MonthViewState;

/// What the email worker reads and writes in the ledger. Errors are plain
/// messages: the worker only logs them and tries again later.
#[async_trait]
pub trait AmazonLedger: Send + Sync {
    /// The user's row stored under the duplicate-check `key`
    /// (`amazon:<order number>` or `amazon:inflow:<Message-Id>`), if any.
    ///
    /// # Errors
    /// A message when the ledger cannot be read.
    async fn find_by_key(&self, user_id: UserId, key: &str) -> Result<Option<Transaction>, String>;

    /// The open month a new row dated `date` can be written to.
    ///
    /// # Errors
    /// Why no row can be written there (closed, future, before tracking).
    async fn open_month_for(
        &self,
        user_id: UserId,
        date: NaiveDate,
        tracking_start_date: NaiveDate,
    ) -> Result<MonthId, String>;

    /// Insert a new row.
    ///
    /// # Errors
    /// A message when the row cannot be saved (including a duplicate key).
    async fn save_row(&self, row: &Transaction) -> Result<(), String>;
}

/// The real ledger: the app's month-view repositories.
pub struct MonthViewLedger {
    month_view: MonthViewState,
}

impl MonthViewLedger {
    /// Wrap the month-view state.
    #[must_use]
    pub fn new(month_view: MonthViewState) -> Self {
        Self { month_view }
    }
}

#[async_trait]
impl AmazonLedger for MonthViewLedger {
    async fn find_by_key(&self, user_id: UserId, key: &str) -> Result<Option<Transaction>, String> {
        Ok(self
            .month_view
            .transactions
            .find_by_plaid_transaction_id(key)
            .await
            .map_err(|e| e.to_string())?
            .filter(|t| t.user_id == user_id))
    }

    async fn open_month_for(
        &self,
        user_id: UserId,
        date: NaiveDate,
        tracking_start_date: NaiveDate,
    ) -> Result<MonthId, String> {
        crate::services::assistant::resolve_open_month_for_write(
            user_id,
            date,
            tracking_start_date,
            &self.month_view,
        )
        .await
        .map(|m| m.id)
        .map_err(|e| match &e {
            dioxus::prelude::ServerFnError::ServerError { message, .. } => message.clone(),
            other => other.to_string(),
        })
    }

    async fn save_row(&self, row: &Transaction) -> Result<(), String> {
        self.month_view
            .transactions
            .save(row, None)
            .await
            .map_err(|e| e.to_string())
    }
}
