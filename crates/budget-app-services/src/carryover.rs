//! Carryover corrections (`BUDGET-ROLLOVER-INTEGRITY-1`, `BUDGET-NO-DOUBLE-CHARGE-1`).
//!
//! A month's net is frozen into the NEXT month's rollover row when that month is
//! created, and rollover rows are never edited. So a later change to an earlier
//! month never reaches the running balance on its own. Two everyday cases:
//!
//! - **Pending settled across months.** A March pending charge counted in
//!   March's net, so April's rollover already paid for it. When the April bank
//!   charge settles it, deleting the March pending row does not undo that, and
//!   the April charge counts again: a double count.
//! - **Late import.** A bank CSV downloaded in early April carries charges dated
//!   late March. They land in closed March after its net was frozen, so the
//!   running balance never sees them.
//!
//! The fix keeps the frozen rows untouched and posts one auditable **carryover
//! correction** row (`Transaction::is_carryover_correction`, migration m0016) in
//! the CURRENT month, in the rollover bucket, for the net change the frozen
//! months missed. It counts in the month net like the rollover row itself, and is
//! excluded from spending totals.
//!
//! "Frozen" is exact rather than status-based: month `M` is frozen once month
//! `M+1` has its rollover row, and the freeze time is that row's `created_at`.
//!
//! What a frozen month has already carried for one row (see [`carried_by`]):
//! - created before the freeze: what the freeze saw, its stored contribution;
//! - created after the freeze and already triaged: its stored contribution too,
//!   because triaging it posted a correction at the time;
//! - created after the freeze and still untriaged: nothing yet; triage carries it.
//!
//! A change is then `(what the row should carry now, in its new month) − (what it
//! carried, in its old month)`, so a bank date correction that moves a row across
//! months is handled as well. Every writer shares this one definition: `/pending`
//! triage directly, and the Plaid sync engine through the domain
//! [`budget_domain::CarryoverCorrector`] port (`docs/PLAID_SYNC_DESIGN.md` §2.4).

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use chrono_tz::America::New_York;

use budget_domain::carryover::CarryoverCorrector;
use budget_domain::enums::{TransactionSource, TransactionStatus};
use budget_domain::error::DomainError;
use budget_domain::ids::{MonthId, TransactionId};
use budget_domain::money::Money;
use budget_domain::month::Month;
use budget_domain::predicates::{counts_in_actual, counts_in_month_expense_remaining};
use budget_domain::repositories::{BudgetRepository, MonthRepository, TransactionRepository};
use budget_domain::transaction::Transaction;

use crate::month_lifecycle::{is_pending_deferred_past_month, year_month_in_home_tz};

/// One row's signed contribution to its month's `D5` net, excluding the fixed
/// `expected_income` term (`net = Σ contributions − expected_income`).
///
/// Mirrors `MonthLifecycleService::month_net_for` exactly: a settled income row
/// adds its amount (the `actual_income` term); any other row adds its amount iff
/// [`counts_in_month_expense_remaining`] says it counts, unless it is an open
/// pending/expected row deferred past `(year, month)` by the last-business-day
/// rule. `buffer_financed` marks a spread-over-months tracking row (zero impact).
#[must_use]
pub fn row_net_contribution(
    txn: &Transaction,
    year: i32,
    month: i32,
    buffer_financed: bool,
) -> Money {
    if txn.is_income() {
        return if counts_in_actual(txn.status) {
            txn.amount
        } else {
            Money::ZERO
        };
    }
    if buffer_financed || is_pending_deferred_past_month(txn, year, month) {
        return Money::ZERO;
    }
    if counts_in_month_expense_remaining(txn, &[], &[]) {
        txn.amount
    } else {
        Money::ZERO
    }
}

pub use budget_domain::carryover::RowChange;

/// Computes carryover corrections (see the module docs).
pub struct CarryoverService {
    months: Arc<dyn MonthRepository>,
    transactions: Arc<dyn TransactionRepository>,
    budgets: Arc<dyn BudgetRepository>,
}

impl CarryoverService {
    /// Wire the service from its collaborators (`SERVICE-DI-1`).
    #[must_use]
    pub fn new(
        months: Arc<dyn MonthRepository>,
        transactions: Arc<dyn TransactionRepository>,
        budgets: Arc<dyn BudgetRepository>,
    ) -> Self {
        Self {
            months,
            transactions,
            budgets,
        }
    }

    /// When `month`'s net was frozen into the next month's rollover row, if it has
    /// been (`None` while `month` is still the running month).
    ///
    /// # Errors
    /// [`DomainError`] on any persistence failure.
    pub async fn frozen_at(&self, month: &Month) -> Result<Option<DateTime<Utc>>, DomainError> {
        let (next_year, next_month) = if month.month >= 12 {
            (month.year + 1, 1)
        } else {
            (month.year, month.month + 1)
        };
        let Some(next) = self
            .months
            .find_by_year_month(month.user_id, next_year, next_month)
            .await?
        else {
            return Ok(None);
        };
        Ok(self
            .transactions
            .find_rollover_for_month(next.id)
            .await?
            .map(|rollover| rollover.created_at))
    }

    /// The net change, summed over `changes`, that frozen months have NOT yet
    /// carried forward. Zero when every touched month is still running.
    ///
    /// # Errors
    /// [`DomainError`] on any persistence failure or a missing month row.
    pub async fn missed_net_change(&self, changes: &[RowChange<'_>]) -> Result<Money, DomainError> {
        let mut missed = Money::ZERO;
        for change in changes {
            let (now_carries, buffer_financed) = match change {
                RowChange::Rewritten {
                    after,
                    after_buffer_financed,
                    ..
                } => (Some(*after), *after_buffer_financed),
                RowChange::Deleted(_) => (None, false),
            };
            let should_carry = match now_carries {
                Some(after) => self.carried_by(after, buffer_financed).await?,
                None => Money::ZERO,
            };
            let carried = self.carried_by(change.stored(), false).await?;
            missed += should_carry - carried;
        }
        Ok(missed)
    }

    /// What `row`'s month carries forward for it, if that month is frozen (see the
    /// module docs); zero while its month is still running, since the running
    /// month's own net picks the row up directly.
    async fn carried_by(
        &self,
        row: &Transaction,
        buffer_financed: bool,
    ) -> Result<Money, DomainError> {
        let month = self.month(row.month_id).await?;
        let Some(frozen_at) = self.frozen_at(&month).await? else {
            return Ok(Money::ZERO);
        };
        if row.created_at < frozen_at || row.is_triaged() {
            Ok(row_net_contribution(
                row,
                month.year,
                month.month,
                buffer_financed,
            ))
        } else {
            Ok(Money::ZERO)
        }
    }

    /// Build the carryover correction for `changes`, posted in the current month
    /// (`America/New_York`) in its rollover bucket, or `None` when nothing was
    /// missed. The caller saves it in the same unit of work as the changes
    /// (`SERVICE-TX-1`).
    ///
    /// # Errors
    /// [`DomainError::IllegalState`] if the current month has not been opened yet
    /// or its budget has no rollover bucket; any persistence failure.
    pub async fn correction_for(
        &self,
        changes: &[RowChange<'_>],
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<Transaction>, DomainError> {
        let missed = self.missed_net_change(changes).await?;
        if missed == Money::ZERO {
            return Ok(None);
        }
        let Some(user_id) = changes.first().map(|c| c.stored().user_id) else {
            return Ok(None);
        };

        let (year, month) = year_month_in_home_tz(now);
        let current = self
            .months
            .find_by_year_month(user_id, year, month)
            .await?
            .ok_or_else(|| {
                DomainError::IllegalState(
                    "this month has not been opened yet; open the Ledger once, then retry"
                        .to_owned(),
                )
            })?;
        let bucket = self
            .budgets
            .find_rollover_bucket(current.budget_id)
            .await?
            .ok_or_else(|| {
                DomainError::IllegalState(
                    "this month's budget has no rollover (Other) category".to_owned(),
                )
            })?;

        Ok(Some(Transaction {
            id: TransactionId::generate(),
            user_id,
            month_id: current.id,
            category_id: Some(bucket.id),
            account_id: None,
            date: now.with_timezone(&New_York).date_naive(),
            amount: missed,
            description: "Prior-month carryover correction".to_owned(),
            source: TransactionSource::Manual,
            plaid_transaction_id: None,
            status: TransactionStatus::Settled,
            income_kind: None,
            is_rollover: false,
            is_fund_draw: false,
            is_carryover_correction: true,
            split_parent_id: None,
            held_label: None,
            local_name: None,
            matched_transaction_id: None,
            comment: Some(reason.to_owned()),
            is_transfer: false,
            plaid_category: None,
            created_at: now,
            updated_at: now,
        }))
    }

    async fn month(&self, id: MonthId) -> Result<Month, DomainError> {
        self.months
            .find_by_id(id)
            .await?
            .ok_or_else(|| DomainError::Invariant(format!("month {id} not found")))
    }
}

#[async_trait]
impl CarryoverCorrector for CarryoverService {
    async fn correction_for(
        &self,
        changes: &[RowChange<'_>],
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<Transaction>, DomainError> {
        Self::correction_for(self, changes, reason, now).await
    }
}

#[cfg(test)]
mod tests;
