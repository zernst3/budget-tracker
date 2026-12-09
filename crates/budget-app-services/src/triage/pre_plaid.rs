//! Pending charges entered before the switch to Plaid (Paste Pending, CSV) that
//! Plaid has not taken over yet (`docs/PLAID_SYNC_DESIGN.md` §2.10).
//!
//! Each Plaid sync hands such a charge to its Plaid transaction when one matches.
//! A charge Plaid never shows (a hold that was cancelled before the switch, or a
//! card Plaid does not cover) stays open. These rows carry no account, so the app
//! cannot tell those two cases apart; the user removes the ones that never posted.
//! Removal posts a carryover correction when the row's month already rolled over
//! (`BUDGET-ROLLOVER-INTEGRITY-1`), in the same unit of work (`SERVICE-TX-1`).

use std::sync::Arc;

use chrono::{DateTime, Utc};

use budget_domain::error::{DomainError, RepositoryError};
use budget_domain::ids::{TransactionId, UserId};
use budget_domain::transaction::Transaction;
use budget_domain::uow::{UnitOfWork, UowProviderExt};

use super::{RowChange, TriageService};

impl TriageService {
    /// Every pending charge for `user_id` entered outside Plaid that Plaid has not
    /// taken over yet, oldest first.
    ///
    /// # Errors
    /// [`DomainError`] on any persistence failure.
    pub async fn pre_plaid_pending(
        &self,
        user_id: UserId,
    ) -> Result<Vec<Transaction>, DomainError> {
        Ok(self
            .transactions
            .list_open_pending_charges(user_id)
            .await?
            .into_iter()
            .filter(Transaction::is_pre_plaid_pending)
            .collect())
    }

    /// Remove one pre-Plaid pending charge that never posted, with the carryover
    /// correction its month needs if that month already rolled over.
    ///
    /// # Errors
    /// [`RepositoryError::NotFound`] when the row is missing or not the user's;
    /// [`DomainError::IllegalState`] when it is not a pre-Plaid pending charge
    /// (Plaid's own pending charges are removed by Plaid, never by hand); any
    /// persistence failure.
    pub async fn remove_pre_plaid_pending(
        &self,
        user_id: UserId,
        id: TransactionId,
        now: DateTime<Utc>,
    ) -> Result<(), DomainError> {
        let Some(row) = self.transactions.find_by_id(id).await? else {
            return Err(DomainError::Repository(RepositoryError::NotFound));
        };
        if row.user_id != user_id {
            return Err(DomainError::Repository(RepositoryError::NotFound));
        }
        if !row.is_pre_plaid_pending() {
            return Err(DomainError::IllegalState(
                "only a pending charge entered before the switch to Plaid can be removed by \
                 hand; Plaid settles or removes its own pending charges"
                    .to_owned(),
            ));
        }
        let reason = format!(
            "Carries forward the removal of \"{}\" ({}): a pending charge from before the \
             switch to Plaid that never posted, in a month whose leftover had already rolled \
             into later months.",
            row.description, row.date
        );
        let correction = self
            .carryover
            .correction_for(&[RowChange::Deleted(&row)], &reason, now)
            .await?;

        let transactions = Arc::clone(&self.transactions);
        self.uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    transactions.delete(row.id, Some(uow)).await?;
                    if let Some(correction) = &correction {
                        transactions.save(correction, Some(uow)).await?;
                    }
                    Ok::<(), RepositoryError>(())
                })
            })
            .await?;
        Ok(())
    }
}
