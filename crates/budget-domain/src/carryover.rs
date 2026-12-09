//! The carryover-correction port (`BUDGET-ROLLOVER-INTEGRITY-1`,
//! `BUDGET-NO-DOUBLE-CHARGE-1`, `docs/PLAID_SYNC_DESIGN.md` §2.4).
//!
//! A month's net is frozen into the next month's rollover row, which is never
//! edited. Any later change to a frozen month (a pending charge settled in a later
//! month, a late import, a bank correction) is carried forward by one auditable
//! correction row in the current month instead.
//!
//! The calculation lives in `budget-app-services` (`CarryoverService`). Writers
//! that cannot depend on app-services (the Plaid sync engine in
//! `budget-infrastructure`, `ARCH-STRICT-LAYERING-1`) receive it through this
//! object-safe port, injected at wiring time (`SERVICE-DI-1`), and save the
//! returned row in the same unit of work as their own changes (`SERVICE-TX-1`).

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::error::DomainError;
use crate::transaction::Transaction;

/// A change to one row, described for the correction calculation.
#[derive(Debug, Clone)]
pub enum RowChange<'a> {
    /// A row rewritten in place (triaged, updated by a bank sync, or taken over by
    /// its settled charge): its stored state `before` and the state about to be
    /// saved `after`. The two may sit in different months (a bank date change).
    Rewritten {
        /// The row as currently stored.
        before: &'a Transaction,
        /// The row as it will be saved.
        after: &'a Transaction,
        /// `after` is a spread-over-months tracking row (zero month impact).
        after_buffer_financed: bool,
    },
    /// A row about to be deleted (a settled pending charge, a bank-removed row).
    Deleted(&'a Transaction),
}

impl RowChange<'_> {
    /// The row as currently stored (the `before` side of the change).
    #[must_use]
    pub const fn stored(&self) -> &Transaction {
        match self {
            Self::Rewritten { before, .. } => before,
            Self::Deleted(row) => row,
        }
    }
}

/// Builds the carryover correction for a set of row changes.
#[async_trait]
pub trait CarryoverCorrector: Send + Sync {
    /// The correction row for `changes`, posted in the current month
    /// (`America/New_York`) in its rollover bucket, or `None` when no frozen month
    /// missed anything. `reason` becomes the row's comment. The caller saves the
    /// returned row in the same unit of work as the changes.
    ///
    /// # Errors
    /// [`DomainError::IllegalState`] when a correction is needed but the current
    /// month is not open yet or has no rollover bucket; any persistence failure.
    async fn correction_for(
        &self,
        changes: &[RowChange<'_>],
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<Transaction>, DomainError>;
}
