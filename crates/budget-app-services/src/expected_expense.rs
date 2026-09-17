//! The expected-expense match service (`SPEC §4.10` / `§12`,
//! `BUDGET-SETTLE-ON-MATCH-1`, build step A1).
//!
//! An **expected expense** is a manually-entered `status='expected'` placeholder
//! that RESERVES budget in its target month before the real charge lands
//! (`SPEC §4.10`). When the real charge arrives (Plaid or manual), the user
//! **matches** it to the placeholder; the placeholder is then settled by the real
//! transaction — never both, so the pair counts exactly once
//! (`BUDGET-NO-DOUBLE-CHARGE-1`).
//!
//! This service owns the **forward** match path. It persists the link as
//! `transactions.matched_transaction_id` on the placeholder row
//! (migration m0003): once set, the placeholder is a *matched placeholder*
//! ([`budget_domain::transaction::Transaction::is_matched_placeholder`]) and is
//! excluded from budget math — the real transaction counts instead.
//!
//! The **reverse** path (Plaid `removed` un-matches the placeholder) lives in the
//! Plaid sync engine (`budget-infrastructure`), where the removal is observed: it
//! reads `matched_transaction_id` via
//! [`budget_domain::repositories::TransactionRepository::find_expected_matched_to`],
//! restores the placeholder, and clears the link before deleting the real row.
//!
//! Holds `Arc<dyn _>` collaborators (`SERVICE-DI-1`), contains no `db.*`
//! (`ARCH-STRICT-LAYERING-1`), and writes through the [`UowProvider`] closure
//! (`SERVICE-TX-1`).

use std::sync::Arc;

use chrono::{DateTime, Utc};

use budget_domain::enums::TransactionStatus;
use budget_domain::error::DomainError;
use budget_domain::ids::TransactionId;
use budget_domain::repositories::TransactionRepository;
use budget_domain::uow::{UnitOfWork, UowProvider, UowProviderExt};

/// Orchestrates the expected-expense match-and-replace use case (`SPEC §4.10`).
pub struct ExpectedExpenseService {
    transactions: Arc<dyn TransactionRepository>,
    uow: Arc<dyn UowProvider>,
}

impl ExpectedExpenseService {
    /// Wire the service from its collaborators (`SERVICE-DI-1`).
    #[must_use]
    pub fn new(transactions: Arc<dyn TransactionRepository>, uow: Arc<dyn UowProvider>) -> Self {
        Self { transactions, uow }
    }

    /// Match an `expected` placeholder to the real transaction that settles it,
    /// persisting the link on the placeholder row (`BUDGET-SETTLE-ON-MATCH-1`).
    ///
    /// After this, the placeholder is a *matched placeholder* and drops out of
    /// budget math (the real transaction counts instead), so the placeholder/real
    /// pair counts exactly once (`BUDGET-NO-DOUBLE-CHARGE-1`).
    ///
    /// Validates the match before writing:
    ///   - the placeholder must exist and be `status='expected'`,
    ///   - the placeholder must not already be matched (idempotent re-match to the
    ///     SAME real txn is a no-op; matching to a DIFFERENT one is rejected),
    ///   - the real transaction must exist,
    ///   - a placeholder is never matched to itself.
    ///
    /// # Errors
    /// [`DomainError::Invariant`] if any precondition fails;
    /// [`DomainError::Repository`] on any persistence failure.
    pub async fn match_expected(
        &self,
        placeholder_id: TransactionId,
        real_transaction_id: TransactionId,
        now: DateTime<Utc>,
    ) -> Result<(), DomainError> {
        if placeholder_id == real_transaction_id {
            return Err(DomainError::Invariant(
                "a placeholder cannot be matched to itself".to_owned(),
            ));
        }

        let mut placeholder = self
            .transactions
            .find_by_id(placeholder_id)
            .await?
            .ok_or_else(|| {
                DomainError::Invariant(format!("expected placeholder {placeholder_id} not found"))
            })?;

        if !matches!(placeholder.status, TransactionStatus::Expected) {
            return Err(DomainError::Invariant(format!(
                "transaction {placeholder_id} is not an expected placeholder (status={:?})",
                placeholder.status
            )));
        }

        // Idempotent: re-matching to the same real txn is a no-op; re-matching to a
        // different one is rejected (un-match first).
        match placeholder.matched_transaction_id {
            Some(existing) if existing == real_transaction_id => return Ok(()),
            Some(existing) => {
                return Err(DomainError::Invariant(format!(
                    "placeholder {placeholder_id} is already matched to {existing}; \
                     un-match before re-matching"
                )));
            }
            None => {}
        }

        // The real transaction must exist (the charge we are settling against),
        // AND it must already be Settled — not still Pending at Plaid. A Pending
        // row is exactly the row `drop_superseded_pending` (budget-infrastructure
        // plaid/sync_engine.rs) deletes once Plaid settles it under a NEW
        // `plaid_transaction_id`; the self-referential FK (m0003,
        // `ON DELETE SET NULL`) would then silently clear THIS link, restoring the
        // placeholder while the new settled row also counts — double-charging the
        // same expense (`BUDGET-NO-DOUBLE-CHARGE-1`). Matching only once the real
        // charge has actually settled closes that hole: a settled row's
        // `plaid_transaction_id` is never the target of `pending_transaction_id`
        // supersession, so it is never deleted out from under the match.
        let real_txn = self
            .transactions
            .find_by_id(real_transaction_id)
            .await?
            .ok_or_else(|| {
                DomainError::Invariant(format!("real transaction {real_transaction_id} not found"))
            })?;
        if !matches!(real_txn.status, TransactionStatus::Settled) {
            return Err(DomainError::Invariant(format!(
                "real transaction {real_transaction_id} is not settled yet (status={:?}); \
                 match only after it settles — a still-Pending row can be deleted by \
                 drop_superseded_pending on settlement, and the ON DELETE SET NULL FK \
                 would silently restore this placeholder while the new settled row \
                 also counts",
                real_txn.status
            )));
        }

        // The real transaction must not already be claimed by a DIFFERENT
        // placeholder. Without this guard two placeholders can both link to the
        // same real transaction: both become matched placeholders and drop out of
        // budget math, so one placeholder's reserved spend silently vanishes
        // (`BUDGET-NO-DOUBLE-CHARGE-1`), and `find_expected_matched_to` can only
        // ever restore one of them on un-match, stranding the other.
        if let Some(existing_claim) = self
            .transactions
            .find_expected_matched_to(real_transaction_id)
            .await?
            .filter(|c| c.id != placeholder_id)
        {
            return Err(DomainError::Invariant(format!(
                "real transaction {real_transaction_id} is already matched to \
                 placeholder {}; un-match it before matching {placeholder_id}",
                existing_claim.id
            )));
        }

        placeholder.matched_transaction_id = Some(real_transaction_id);
        placeholder.updated_at = now;

        let transactions = Arc::clone(&self.transactions);
        self.uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    transactions.save(&placeholder, Some(uow)).await?;
                    Ok(())
                })
            })
            .await?;
        Ok(())
    }

    /// Un-match the placeholder linked to a given real transaction, restoring it
    /// and clearing the link (`BUDGET-SETTLE-ON-MATCH-1`).
    ///
    /// This is the inverse of [`match_expected`]. It looks the placeholder up by
    /// the stored link (`find_expected_matched_to`), clears
    /// `matched_transaction_id`, and saves — restoring the placeholder to an active
    /// (budget-reserving) `expected` state. Returns the restored placeholder's id,
    /// or `None` if no placeholder was matched to that real transaction (idempotent
    /// no-op).
    ///
    /// The Plaid `removed` reverse path in the sync engine implements the same
    /// restore inline (it must run inside the same unit of work as the row delete);
    /// this method is the service-layer entry for a manual un-match.
    ///
    /// # Errors
    /// [`DomainError::Repository`] on any persistence failure.
    pub async fn unmatch_by_real_transaction(
        &self,
        real_transaction_id: TransactionId,
        now: DateTime<Utc>,
    ) -> Result<Option<TransactionId>, DomainError> {
        let Some(mut placeholder) = self
            .transactions
            .find_expected_matched_to(real_transaction_id)
            .await?
        else {
            return Ok(None);
        };
        let restored_id = placeholder.id;
        placeholder.matched_transaction_id = None;
        placeholder.updated_at = now;

        let transactions = Arc::clone(&self.transactions);
        self.uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    transactions.save(&placeholder, Some(uow)).await?;
                    Ok(())
                })
            })
            .await?;
        Ok(Some(restored_id))
    }
}

#[cfg(test)]
mod tests;
