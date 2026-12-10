//! Splitting one bank row into parts, and held money (`docs/PLAID_SYNC_DESIGN.md`
//! §2.11, migration m0018).
//!
//! Both rest on the existing transfer exclusion (`BUDGET-TRANSFER-EXCLUDE-1`): a
//! split bank row and a held-money row are transfers, so every budget sum (the
//! domain predicate and each SQL mirror) already leaves them out. Nothing new is
//! added to the budget math, so no aggregate can miss the new cases.
//!
//! - **Split.** The bank row becomes a transfer and gets manual parts in the
//!   same month, on the same date and account, summing to it exactly. Each part
//!   lands in the inbox and is triaged on its own (income, held money, an
//!   expense). Splitting needs no carryover correction: the bank row stops
//!   counting and its parts, the same total in the same month, start counting.
//!   The parts keep the bank row's `created_at` so the rolled-month freeze check
//!   (`BUDGET-ROLLOVER-INTEGRITY-1`) treats them exactly as it treated the row.
//! - **Held money.** Money that is not the user's to spend: a deposit received
//!   and owed back, or paid out and owed back to the user. The row becomes a
//!   transfer with a `held_label`; the label's sum is what is still held. Returning
//!   the money is held under the same label, which brings the balance to zero.
//!   Never income and never an expense, in either direction.
//! - **Undo** puts the row (and, for a split, the bank row) back in the inbox,
//!   with a carryover correction when a rolled month's figure changes.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use budget_domain::enums::{TransactionSource, TransactionStatus};
use budget_domain::error::{DomainError, RepositoryError};
use budget_domain::ids::{TransactionId, UserId};
use budget_domain::money::Money;
use budget_domain::transaction::Transaction;
use budget_domain::uow::{UnitOfWork, UowProviderExt};

use super::{RowChange, TriageService};

/// The longest held-money label accepted.
pub const MAX_HELD_LABEL_CHARS: usize = 80;
/// The most parts one payment may be split into.
pub const MAX_SPLIT_PARTS: usize = 10;

/// One held-money balance: every row under one label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBalance {
    /// The label, as the user typed it.
    pub label: String,
    /// The sum of the label's rows. Positive: money held for someone else (owed
    /// back by the user). Negative: money owed back to the user. Zero: settled.
    pub balance: Money,
    /// The label's rows, oldest first.
    pub rows: Vec<Transaction>,
}

impl TriageService {
    /// Load `id` for `user_id` as a settled inbox row: not categorized, not a
    /// transfer, not income, not a system row. Missing or another user's row is
    /// [`RepositoryError::NotFound`].
    async fn settled_inbox_row(
        &self,
        user_id: UserId,
        id: TransactionId,
        action: &str,
    ) -> Result<Transaction, DomainError> {
        let row = self.owned_row(user_id, id).await?;
        let refusal = if row.status != TransactionStatus::Settled {
            Some("only a posted (settled) transaction")
        } else if row.category_id.is_some() || row.is_transfer || row.is_income() {
            Some("only a transaction still waiting in the triage inbox")
        } else if row.is_carryover() || row.is_fund_draw {
            Some("a system row never")
        } else {
            None
        };
        match refusal {
            Some(reason) => Err(DomainError::IllegalState(format!(
                "{reason} can be {action}"
            ))),
            None => Ok(row),
        }
    }

    async fn owned_row(
        &self,
        user_id: UserId,
        id: TransactionId,
    ) -> Result<Transaction, DomainError> {
        match self.transactions.find_by_id(id).await? {
            Some(row) if row.user_id == user_id => Ok(row),
            _ => Err(DomainError::Repository(RepositoryError::NotFound)),
        }
    }

    /// The parts `parent` was split into (they share its month).
    async fn split_parts(&self, parent: &Transaction) -> Result<Vec<Transaction>, DomainError> {
        Ok(self
            .transactions
            .list_for_month(parent.month_id)
            .await?
            .into_iter()
            .filter(|t| t.split_parent_id == Some(parent.id))
            .collect())
    }

    /// Whether `row` is a bank row that was split into parts.
    ///
    /// # Errors
    /// [`DomainError`] on any persistence failure.
    pub async fn is_split_payment(&self, row: &Transaction) -> Result<bool, DomainError> {
        Ok(row.is_transfer && !self.split_parts(row).await?.is_empty())
    }

    /// Mark an inbox row as held money under `label`: excluded from income and
    /// expenses, counted in the label's held balance.
    ///
    /// # Errors
    /// [`DomainError::Invariant`] for an empty or over-long label;
    /// [`DomainError::IllegalState`] when the row is not a settled inbox row;
    /// [`RepositoryError::NotFound`] when it is missing or not the user's; any
    /// persistence failure.
    pub async fn hold(
        &self,
        user_id: UserId,
        id: TransactionId,
        label: &str,
        comment: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<(), DomainError> {
        let label = label.trim();
        if label.is_empty() {
            return Err(DomainError::Invariant(
                "held money needs a name, for example \"Sublet security deposit\"".to_owned(),
            ));
        }
        if label.chars().count() > MAX_HELD_LABEL_CHARS {
            return Err(DomainError::Invariant(format!(
                "a held-money name is at most {MAX_HELD_LABEL_CHARS} characters"
            )));
        }
        let before = self
            .settled_inbox_row(user_id, id, "marked as held money")
            .await?;
        let mut after = before.clone();
        after.is_transfer = true;
        after.held_label = Some(label.to_owned());
        after.comment = comment;
        after.updated_at = now;
        let correction = self
            .carryover_correction(&before, &after, false, None, now)
            .await?;

        let transactions = Arc::clone(&self.transactions);
        self.uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    transactions.save(&after, Some(uow)).await?;
                    if let Some(correction) = &correction {
                        transactions.save(correction, Some(uow)).await?;
                    }
                    Ok::<(), RepositoryError>(())
                })
            })
            .await?;
        Ok(())
    }

    /// Split a settled inbox row into `parts` (signed like the row, summing to it
    /// exactly). Returns the new parts' ids, in order; each lands in the inbox.
    ///
    /// # Errors
    /// [`DomainError::Invariant`] when the parts are fewer than 2, more than
    /// [`MAX_SPLIT_PARTS`], zero, of the wrong sign, or do not sum to the row;
    /// [`DomainError::IllegalState`] when the row is not a settled inbox row or is
    /// itself a part; [`RepositoryError::NotFound`] when it is missing or not the
    /// user's; any persistence failure.
    pub async fn split(
        &self,
        user_id: UserId,
        id: TransactionId,
        parts: &[Money],
        now: DateTime<Utc>,
    ) -> Result<Vec<TransactionId>, DomainError> {
        let parent = self.settled_inbox_row(user_id, id, "split").await?;
        if parent.is_split_part() {
            return Err(DomainError::IllegalState(
                "a part of a split payment cannot be split again; undo the split and split the payment into more parts"
                    .to_owned(),
            ));
        }
        validate_parts(parent.amount, parts)?;

        let count = parts.len();
        let children: Vec<Transaction> = parts
            .iter()
            .enumerate()
            .map(|(i, amount)| split_part(&parent, *amount, i + 1, count, now))
            .collect();
        let ids: Vec<TransactionId> = children.iter().map(|t| t.id).collect();
        let mut parent = parent;
        parent.is_transfer = true;
        parent.updated_at = now;

        let transactions = Arc::clone(&self.transactions);
        self.uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    transactions.save(&parent, Some(uow)).await?;
                    for child in &children {
                        transactions.save(child, Some(uow)).await?;
                    }
                    Ok::<(), RepositoryError>(())
                })
            })
            .await?;
        Ok(ids)
    }

    /// Undo the most specific thing on the row, putting it back in the inbox:
    /// for held money, only the hold (a held part of a split stays a part); for
    /// any other split row (the bank row or a part), the whole split, deleting the
    /// parts whatever they were triaged as. Posts a carryover correction when a
    /// rolled month changes.
    ///
    /// # Errors
    /// [`DomainError::IllegalState`] when the row is neither;
    /// [`RepositoryError::NotFound`] when it is missing or not the user's; any
    /// persistence failure.
    pub async fn undo_split_or_hold(
        &self,
        user_id: UserId,
        id: TransactionId,
        now: DateTime<Utc>,
    ) -> Result<(), DomainError> {
        let row = self.owned_row(user_id, id).await?;
        if row.is_held() {
            return self.undo_hold(row, now).await;
        }
        let parent = match row.split_parent_id {
            Some(parent_id) => Some(self.owned_row(user_id, parent_id).await?),
            None if self.is_split_payment(&row).await? => Some(row.clone()),
            None => None,
        };
        if let Some(parent) = parent {
            return self.undo_split(parent, now).await;
        }
        Err(DomainError::IllegalState(
            "this transaction is neither a split payment nor held money".to_owned(),
        ))
    }

    async fn undo_split(&self, parent: Transaction, now: DateTime<Utc>) -> Result<(), DomainError> {
        let parts = self.split_parts(&parent).await?;
        let mut after = parent.clone();
        after.is_transfer = false;
        after.updated_at = now;
        let mut changes = vec![RowChange::Rewritten {
            before: &parent,
            after: &after,
            after_buffer_financed: false,
        }];
        changes.extend(parts.iter().map(RowChange::Deleted));
        let reason = format!(
            "Carries forward undoing the split of \"{}\" ({}) in a month whose leftover had \
             already rolled into later months.",
            parent.description, parent.date
        );
        let correction = self
            .carryover
            .correction_for(&changes, &reason, now)
            .await?;
        let part_ids: Vec<TransactionId> = parts.iter().map(|t| t.id).collect();

        let transactions = Arc::clone(&self.transactions);
        self.uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    for part_id in &part_ids {
                        transactions.delete(*part_id, Some(uow)).await?;
                    }
                    transactions.save(&after, Some(uow)).await?;
                    if let Some(correction) = &correction {
                        transactions.save(correction, Some(uow)).await?;
                    }
                    Ok::<(), RepositoryError>(())
                })
            })
            .await?;
        Ok(())
    }

    async fn undo_hold(&self, before: Transaction, now: DateTime<Utc>) -> Result<(), DomainError> {
        let mut after = before.clone();
        after.is_transfer = false;
        after.held_label = None;
        after.updated_at = now;
        let correction = self
            .carryover_correction(&before, &after, false, None, now)
            .await?;
        let transactions = Arc::clone(&self.transactions);
        self.uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    transactions.save(&after, Some(uow)).await?;
                    if let Some(correction) = &correction {
                        transactions.save(correction, Some(uow)).await?;
                    }
                    Ok::<(), RepositoryError>(())
                })
            })
            .await?;
        Ok(())
    }

    /// Every held-money balance for `user_id`, by label (alphabetical).
    ///
    /// # Errors
    /// [`DomainError`] on any persistence failure.
    pub async fn held_balances(&self, user_id: UserId) -> Result<Vec<HeldBalance>, DomainError> {
        let mut by_label: BTreeMap<String, Vec<Transaction>> = BTreeMap::new();
        for row in self.transactions.list_held(user_id).await? {
            if let Some(label) = row.held_label.clone() {
                by_label.entry(label).or_default().push(row);
            }
        }
        Ok(by_label
            .into_iter()
            .map(|(label, rows)| HeldBalance {
                balance: rows.iter().fold(Money::ZERO, |sum, t| sum + t.amount),
                label,
                rows,
            })
            .collect())
    }
}

/// Parts must be 2..=[`MAX_SPLIT_PARTS`], each non-zero with the row's sign,
/// summing to the row's amount to the cent.
fn validate_parts(total: Money, parts: &[Money]) -> Result<(), DomainError> {
    if parts.len() < 2 || parts.len() > MAX_SPLIT_PARTS {
        return Err(DomainError::Invariant(format!(
            "split a payment into 2 to {MAX_SPLIT_PARTS} parts"
        )));
    }
    if parts
        .iter()
        .any(|p| p.is_zero() || p.is_negative() != total.is_negative())
    {
        return Err(DomainError::Invariant(
            "every part must be non-zero and go the same direction as the payment".to_owned(),
        ));
    }
    let sum = parts.iter().fold(Money::ZERO, |sum, p| sum + *p);
    if sum.round_to_cents() != total.round_to_cents() {
        return Err(DomainError::Invariant(format!(
            "the parts add up to {} but the payment is {}",
            sum.round_to_cents().as_decimal(),
            total.round_to_cents().as_decimal()
        )));
    }
    Ok(())
}

/// Part `index` of `count` of `parent`: same month, date and account; manual;
/// settled; waiting in the inbox.
fn split_part(
    parent: &Transaction,
    amount: Money,
    index: usize,
    count: usize,
    now: DateTime<Utc>,
) -> Transaction {
    Transaction {
        id: TransactionId::generate(),
        user_id: parent.user_id,
        month_id: parent.month_id,
        category_id: None,
        account_id: parent.account_id,
        date: parent.date,
        amount,
        description: format!("{} (part {index} of {count})", parent.description),
        source: TransactionSource::Manual,
        plaid_transaction_id: None,
        status: TransactionStatus::Settled,
        income_kind: None,
        is_rollover: false,
        is_fund_draw: false,
        is_carryover_correction: false,
        matched_transaction_id: None,
        comment: None,
        is_transfer: false,
        plaid_category: None,
        split_parent_id: Some(parent.id),
        held_label: None,
        local_name: None,
        // The rolled-month check treats the parts as it treated the bank row.
        created_at: parent.created_at,
        updated_at: now,
    }
}
