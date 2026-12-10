//! The cursor-sync + rolling-reconcile engine (`SPEC §6`).
//!
//! Implements the domain [`PlaidSyncEngine`] port. It owns the mechanics that
//! need both the mappers crate (the single sign-flip site, `BUDGET-PLAID-SIGN-1`)
//! and the repositories, which is why it lives in `budget-infrastructure` rather
//! than `budget-app-services` (the latter stays WASM-clean / domain-only).
//!
//! ## What `sync_item` does, in order
//!
//! 1. Loop `/transactions/sync` from the stored cursor until `has_more = false`,
//!    gathering every page of the update (restarting from the stored cursor on
//!    `TRANSACTIONS_SYNC_MUTATION_DURING_PAGINATION`). Plaid only promises that a
//!    pending charge's `removed` and its settled `added` land in the same update,
//!    not the same page, so nothing is applied until the update is complete.
//! 2. Consolidate the update in memory ([`consolidate_update`]): the
//!    repositories read committed rows only, so nothing below may depend on
//!    reading a row written earlier in the same update.
//! 3. Apply the whole update in ONE unit-of-work transaction (`SERVICE-TX-1`),
//!    added first, then modified, then removed:
//!    - **added**: skip any row dated before `tracking_start_date`
//!      (`BUDGET-CUTOVER-1`); dedup by `plaid_transaction_id` (UNIQUE); insert
//!      uncategorized (`category_id = NULL`) with status from Plaid's `pending`
//!      flag (`SPEC §4.4`).
//!    - **added, settled, linked to a pending row** (`pending_transaction_id`):
//!      the settled charge **takes over the pending row** (decision §3.2 of
//!      `docs/PLAID_SYNC_DESIGN.md`): the same row is updated in place with the
//!      settled raw facts and the new `plaid_transaction_id`, so the user's
//!      category, comment, treatments and links survive and the charge counts
//!      once (`BUDGET-NO-DOUBLE-CHARGE-1`). Plaid's later `removed` for the old
//!      pending id then finds nothing and no-ops.
//!    - **modified**: update raw-fact fields in place (amount, date and month,
//!      merchant, pending flag, account, Plaid category). Every user decision
//!      field and `created_at` are kept. A modified row that is new to us but
//!      links to a pending row takes it over, as for `added`.
//!    - **removed**: delete the row, reversing any settlement/match it had driven
//!      (`BUDGET-SETTLE-ON-MATCH-1`). A fixed-category settlement reverses
//!      automatically (predicate-based `fixed_category_spent` — once no settled
//!      rows remain the placeholder stands back in). An expected-expense match is
//!      reversed EXPLICITLY: if a placeholder was matched to the removed real txn
//!      (stored `matched_transaction_id`, m0003), the placeholder is restored and
//!      the link cleared before the row is deleted, in the same unit of work.
//!    - post one carryover correction for whatever the update changed in months
//!      that already rolled over (`BUDGET-ROLLOVER-INTEGRITY-1`), computed by the
//!      injected [`CarryoverCorrector`] port (`ARCH-STRICT-LAYERING-1`);
//!    - persist the cursor.
//! 4. After the update, run the rolling 30-day reconcile, clamped to
//!    `max(today - 30d, tracking_start_date)` (`SPEC §6`, `BUDGET-CUTOVER-1`).
//!
//! Idempotent: re-running never duplicates (dedup by `plaid_transaction_id`) and
//! never double-applies (cursor advances; modifications are upserts).
//!
//! ## Shape
//!
//! The per-row apply helpers live on an `Arc`-shareable [`SyncApplier`] (it holds
//! only the repository handles), so they can be moved into the `'static`
//! unit-of-work closures by cloning the `Arc`. [`SeaOrmPlaidSyncEngine`] holds
//! that applier plus the [`PlaidApi`] + [`UowProvider`] it drives.

use async_trait::async_trait;
use chrono::{Datelike, Duration, NaiveDate, Utc};

use budget_domain::carryover::{CarryoverCorrector, RowChange};
use budget_domain::enums::TransactionStatus;
use budget_domain::error::{DomainError, RepositoryError};
use budget_domain::ids::{AccountId, MonthId, PlaidItemId, TransactionId, UserId};
use budget_domain::plaid_api::{
    PlaidApi, PlaidError, PlaidSyncEngine, PlaidSyncPage, PlaidTransaction, SyncSummary,
};
use budget_domain::repositories::{MonthRepository, PlaidItemRepository, TransactionRepository};
use budget_domain::transaction::Transaction;
use budget_domain::uow::{UnitOfWork, UowProvider, UowProviderExt};

use budget_mappers::transactions as txn_mapper;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

mod pre_plaid;

/// `SeaORM`/repository-backed [`PlaidSyncEngine`].
pub struct SeaOrmPlaidSyncEngine {
    plaid: Arc<dyn PlaidApi>,
    applier: Arc<SyncApplier>,
    uow: Arc<dyn UowProvider>,
}

/// The repository-backed per-row apply mechanics, `Arc`-shareable so they move
/// into the `'static` unit-of-work closures.
struct SyncApplier {
    transactions: Arc<dyn TransactionRepository>,
    months: Arc<dyn MonthRepository>,
    plaid_items: Arc<dyn PlaidItemRepository>,
    carryover: Arc<dyn CarryoverCorrector>,
}

/// One row change a page made, kept so the page can post a single carryover
/// correction for it (owned copies; [`RowChange`] borrows them).
enum PageChange {
    /// Rewritten in place: the stored row and the row as saved.
    Rewritten {
        before: Transaction,
        after: Box<Transaction>,
    },
    /// Deleted: the row as it was stored.
    Deleted(Transaction),
}

impl SeaOrmPlaidSyncEngine {
    /// Wire the engine from its collaborators (`SERVICE-DI-1`). `carryover`
    /// computes the correction for changes to months that already rolled over
    /// (the app-services `CarryoverService`, behind the domain port).
    #[must_use]
    pub fn new(
        plaid: Arc<dyn PlaidApi>,
        transactions: Arc<dyn TransactionRepository>,
        months: Arc<dyn MonthRepository>,
        plaid_items: Arc<dyn PlaidItemRepository>,
        uow: Arc<dyn UowProvider>,
        carryover: Arc<dyn CarryoverCorrector>,
    ) -> Self {
        Self {
            plaid,
            applier: Arc::new(SyncApplier {
                transactions,
                months,
                plaid_items,
                carryover,
            }),
            uow,
        }
    }

    /// The rolling 30-day reconcile lower bound (`SPEC §6`, `BUDGET-CUTOVER-1`):
    /// `max(today - 30d, tracking_start_date)`. The clamp IS the cutover guard —
    /// a reconcile never reaches a row dated before day 1.
    fn reconcile_lower_bound(today: NaiveDate, tracking_start_date: NaiveDate) -> NaiveDate {
        let thirty_days_ago = today - Duration::days(30);
        thirty_days_ago.max(tracking_start_date)
    }
}

impl SyncApplier {
    /// The status a Plaid row maps to (`SPEC §4.4`): pending = excluded from
    /// budget math, settled = included.
    const fn status_for(pending: bool) -> TransactionStatus {
        if pending {
            TransactionStatus::Pending
        } else {
            TransactionStatus::Settled
        }
    }

    /// Resolve the month a Plaid transaction belongs to. Plaid `date` is a
    /// calendar date, so month-membership is the date's own `(year, month)` — no
    /// timezone conversion is needed for a date-typed field (`SPEC §6`; D2 governs
    /// instants, not calendar dates). Returns `None` if the month row does not
    /// exist (the caller ran lazy month-init first, so this is an edge / skip).
    async fn resolve_month(
        &self,
        user_id: UserId,
        date: NaiveDate,
    ) -> Result<Option<MonthId>, PlaidError> {
        let year = date.year();
        let month = i32::try_from(date.month()).unwrap_or(1);
        let found = self.months.find_by_year_month(user_id, year, month).await?;
        Ok(found.map(|m| m.id))
    }

    /// Resolve the domain account id for a Plaid account id, if linked. A missing
    /// account is non-fatal: the transaction is still ingested with
    /// `account_id = None` (naming is best-effort, `SPEC §6`).
    async fn resolve_account(
        &self,
        plaid_account_id: &str,
    ) -> Result<Option<AccountId>, PlaidError> {
        let acct = self
            .plaid_items
            .find_account_by_plaid_id(plaid_account_id)
            .await?;
        Ok(acct.map(|a| a.id))
    }

    /// Keep every piece of USER-set state from `stored` on `txn`, a row rebuilt
    /// from Plaid's raw facts. `plaid_dto_to_domain` resets these to their ingest
    /// defaults because it has no notion of what the user did after ingest; a sync
    /// only ever writes raw facts (`docs/PLAID_SYNC_DESIGN.md` §0). `created_at`
    /// is kept too: the carryover freeze check keys off it.
    fn keep_user_decisions(txn: &mut Transaction, stored: &Transaction) {
        txn.category_id = stored.category_id;
        txn.is_transfer = stored.is_transfer;
        txn.income_kind = stored.income_kind;
        txn.comment.clone_from(&stored.comment);
        txn.is_rollover = stored.is_rollover;
        txn.is_fund_draw = stored.is_fund_draw;
        txn.is_carryover_correction = stored.is_carryover_correction;
        txn.matched_transaction_id = stored.matched_transaction_id;
        // Migration m0018: a split bank row keeps its parts' link target (the
        // parts point at this id) and held money keeps its balance name.
        txn.split_parent_id = stored.split_parent_id;
        txn.held_label.clone_from(&stored.held_label);
        txn.local_name.clone_from(&stored.local_name);
        txn.created_at = stored.created_at;
    }

    /// Whether `after` differs from `before` in a field that moves month math
    /// (amount, month, date, status). Unchanged rows (the common reconcile case)
    /// record no change, so the correction check costs nothing for them.
    fn moves_month_math(before: &Transaction, after: &Transaction) -> bool {
        before.amount != after.amount
            || before.month_id != after.month_id
            || before.date != after.date
            || before.status != after.status
    }

    /// Build the domain row for `dto` (the single sign flip, `BUDGET-PLAID-SIGN-1`),
    /// resolving its month and account.
    async fn build_row(
        &self,
        user_id: UserId,
        dto: &PlaidTransaction,
        id: TransactionId,
    ) -> Result<Transaction, PlaidError> {
        let Some(month_id) = self.resolve_month(user_id, dto.date).await? else {
            return Err(PlaidError::Mapping(format!(
                "no month row for transaction dated {}",
                dto.date
            )));
        };
        let account_id = self.resolve_account(&dto.account_id).await?;
        txn_mapper::plaid_dto_to_domain(
            dto,
            id,
            user_id,
            month_id,
            account_id,
            Self::status_for(dto.pending),
            Utc::now(),
        )
        .map_err(|e| PlaidError::Mapping(e.to_string()))
    }

    /// The stored pending row a settled `dto` supersedes, if any: a DISTINCT row
    /// whose `plaid_transaction_id` is the settled charge's
    /// `pending_transaction_id`.
    async fn superseded_pending(
        &self,
        dto: &PlaidTransaction,
    ) -> Result<Option<Transaction>, PlaidError> {
        if dto.pending {
            return Ok(None);
        }
        let Some(pending_id) = dto
            .pending_transaction_id
            .as_ref()
            .filter(|p| *p != &dto.transaction_id)
        else {
            return Ok(None);
        };
        Ok(self
            .transactions
            .find_by_plaid_transaction_id(pending_id)
            .await?)
    }

    /// The settled `dto` takes over its pending row (`docs/PLAID_SYNC_DESIGN.md`
    /// §3.2): same row id, the settled raw facts and new `plaid_transaction_id`,
    /// every user decision kept.
    async fn take_over_pending(
        &self,
        user_id: UserId,
        dto: &PlaidTransaction,
        pending: Transaction,
        uow: &dyn UnitOfWork,
        changes: &mut Vec<PageChange>,
    ) -> Result<(), PlaidError> {
        let mut settled = self.build_row(user_id, dto, pending.id).await?;
        Self::keep_user_decisions(&mut settled, &pending);
        self.transactions.save(&settled, Some(uow)).await?;
        if Self::moves_month_math(&pending, &settled) {
            changes.push(PageChange::Rewritten {
                before: pending,
                after: Box::new(settled),
            });
        }
        Ok(())
    }

    /// Apply one Plaid `added` row. Cutover-guarded, deduped, idempotent.
    async fn apply_added(
        &self,
        user_id: UserId,
        dto: &PlaidTransaction,
        tracking_start_date: NaiveDate,
        uow: &dyn UnitOfWork,
        changes: &mut Vec<PageChange>,
    ) -> Result<AddedOutcome, PlaidError> {
        // BUDGET-CUTOVER-1: never ingest a transaction dated before day 1.
        if dto.date < tracking_start_date {
            return Ok(AddedOutcome::SkippedPreGenesis);
        }
        // Dedup by the UNIQUE plaid_transaction_id (SPEC §5/§6).
        if self
            .transactions
            .find_by_plaid_transaction_id(&dto.transaction_id)
            .await?
            .is_some()
        {
            return Ok(AddedOutcome::AlreadyPresent);
        }
        if let Some(pending) = self.superseded_pending(dto).await? {
            self.take_over_pending(user_id, dto, pending, uow, changes)
                .await?;
            return Ok(AddedOutcome::SettledPending);
        }
        // A brand-new row is untriaged: it lands in the inbox and moves no
        // rolled month until triage carries it (no change recorded).
        let txn = self
            .build_row(user_id, dto, TransactionId::generate())
            .await?;
        self.transactions.save(&txn, Some(uow)).await?;
        Ok(AddedOutcome::Inserted)
    }

    /// Apply one Plaid `modified` row: update raw facts in place, keep every user
    /// decision. Cutover-guarded; upsert keyed on `plaid_transaction_id`
    /// (idempotent).
    async fn apply_modified(
        &self,
        user_id: UserId,
        dto: &PlaidTransaction,
        tracking_start_date: NaiveDate,
        uow: &dyn UnitOfWork,
        changes: &mut Vec<PageChange>,
    ) -> Result<bool, PlaidError> {
        if dto.date < tracking_start_date {
            return Ok(false);
        }
        let existing = self
            .transactions
            .find_by_plaid_transaction_id(&dto.transaction_id)
            .await?;
        let superseded = self.superseded_pending(dto).await?;

        let Some(existing) = existing else {
            // New to us: take over its pending row if it has one, else insert.
            if let Some(pending) = superseded {
                self.take_over_pending(user_id, dto, pending, uow, changes)
                    .await?;
            } else {
                let txn = self
                    .build_row(user_id, dto, TransactionId::generate())
                    .await?;
                self.transactions.save(&txn, Some(uow)).await?;
            }
            return Ok(true);
        };

        let mut txn = self.build_row(user_id, dto, existing.id).await?;
        Self::keep_user_decisions(&mut txn, &existing);
        self.transactions.save(&txn, Some(uow)).await?;
        if Self::moves_month_math(&existing, &txn) {
            changes.push(PageChange::Rewritten {
                before: existing,
                after: Box::new(txn),
            });
        }

        // Both the settled row and its pending row exist (the settled row arrived
        // before this link did): drop the pending row so the charge counts once
        // (BUDGET-NO-DOUBLE-CHARGE-1).
        if let Some(pending) = superseded {
            self.transactions.delete(pending.id, Some(uow)).await?;
            changes.push(PageChange::Deleted(pending));
        }
        Ok(true)
    }

    /// Apply one Plaid `removed` id (delete; reverse any settlement/match it had
    /// driven, `BUDGET-SETTLE-ON-MATCH-1`). Idempotent: a re-removed id no-ops,
    /// and so does the `removed` for a pending id whose row its settled charge
    /// already took over.
    ///
    /// Two reversals, in one unit of work with the delete:
    ///   1. **Fixed-category settlement** reverses automatically via the predicate
    ///      (`fixed_category_spent = settled ? sum(rows) : placeholder`,
    ///      `BUDGET-NO-DOUBLE-CHARGE-1`): once no settled rows remain in the
    ///      category, its placeholder stands back in. Nothing to undo explicitly.
    ///   2. **Expected-expense match** is an EXPLICIT stored link
    ///      (`matched_transaction_id`): if a placeholder was matched to the removed
    ///      real txn, restore it by clearing the link BEFORE deleting the real row,
    ///      so the placeholder reserves budget again.
    async fn apply_removed(
        &self,
        plaid_transaction_id: &str,
        uow: &dyn UnitOfWork,
        changes: &mut Vec<PageChange>,
    ) -> Result<bool, PlaidError> {
        let Some(existing) = self
            .transactions
            .find_by_plaid_transaction_id(plaid_transaction_id)
            .await?
        else {
            return Ok(false);
        };
        self.restore_matched_placeholder(existing.id, uow, changes)
            .await?;
        // A split bank row's parts go with it (§2.11). The FK would cascade them,
        // but they are deleted here so the carryover check sees them: the parts,
        // not the excluded bank row, are what counted in the month.
        if existing.is_transfer {
            let parts: Vec<Transaction> = self
                .transactions
                .list_for_month(existing.month_id)
                .await?
                .into_iter()
                .filter(|t| t.split_parent_id == Some(existing.id))
                .collect();
            for part in parts {
                self.transactions.delete(part.id, Some(uow)).await?;
                changes.push(PageChange::Deleted(part));
            }
        }
        self.transactions.delete(existing.id, Some(uow)).await?;
        changes.push(PageChange::Deleted(existing));
        Ok(true)
    }

    /// If an `expected` placeholder is matched to `real_transaction_id`, restore it
    /// (clear `matched_transaction_id`) so it reserves budget again
    /// (`BUDGET-SETTLE-ON-MATCH-1`). A no-op when nothing is matched to it. Reads
    /// the stored link rather than re-deriving it, and writes in the caller's uow.
    async fn restore_matched_placeholder(
        &self,
        real_transaction_id: TransactionId,
        uow: &dyn UnitOfWork,
        changes: &mut Vec<PageChange>,
    ) -> Result<(), PlaidError> {
        let Some(matched) = self
            .transactions
            .find_expected_matched_to(real_transaction_id)
            .await?
        else {
            return Ok(());
        };
        let mut restored = matched.clone();
        restored.matched_transaction_id = None;
        restored.updated_at = Utc::now();
        self.transactions.save(&restored, Some(uow)).await?;
        changes.push(PageChange::Rewritten {
            before: matched,
            after: Box::new(restored),
        });
        Ok(())
    }

    /// Post one carryover correction for `changes` in the caller's unit of work
    /// (`SERVICE-TX-1`), when they touched a month that already rolled over.
    async fn post_carryover_correction(
        &self,
        changes: &[PageChange],
        uow: &dyn UnitOfWork,
    ) -> Result<(), RepositoryError> {
        if changes.is_empty() {
            return Ok(());
        }
        let row_changes: Vec<RowChange<'_>> = changes
            .iter()
            .map(|c| match c {
                PageChange::Rewritten { before, after } => RowChange::Rewritten {
                    before,
                    after: after.as_ref(),
                    after_buffer_financed: false,
                },
                PageChange::Deleted(row) => RowChange::Deleted(row),
            })
            .collect();
        let reason = carryover_reason(changes);
        let correction = self
            .carryover
            .correction_for(&row_changes, &reason, Utc::now())
            .await
            .map_err(domain_err_to_repo)?;
        if let Some(correction) = correction {
            self.transactions.save(&correction, Some(uow)).await?;
        }
        Ok(())
    }
}

/// The comment on a Plaid-sync carryover correction: which charges moved, and why
/// the row exists.
fn carryover_reason(changes: &[PageChange]) -> String {
    let mut names: Vec<String> = Vec::new();
    for change in changes {
        let row = match change {
            PageChange::Rewritten { after, .. } => after.as_ref(),
            PageChange::Deleted(row) => row,
        };
        let label = format!("\"{}\" ({})", row.description, row.date);
        if !names.contains(&label) {
            names.push(label);
        }
    }
    let shown = names.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    let more = names.len().saturating_sub(3);
    let list = if more > 0 {
        format!("{shown} and {more} more")
    } else {
        shown
    };
    format!(
        "Carries forward Plaid updates to {list}: they changed a month whose leftover had \
         already rolled into later months, so each charge is counted exactly once."
    )
}

/// Carry a [`DomainError`] from the carryover port across the unit-of-work
/// closure boundary (typed on [`RepositoryError`]) so the page rolls back.
fn domain_err_to_repo(e: DomainError) -> RepositoryError {
    match e {
        DomainError::Repository(r) => r,
        other => RepositoryError::Database(other.to_string()),
    }
}

/// Outcome of attempting to apply a Plaid `added` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddedOutcome {
    /// A new row was inserted.
    Inserted,
    /// Skipped because it predates `tracking_start_date` (`BUDGET-CUTOVER-1`).
    SkippedPreGenesis,
    /// Already present (deduped by `plaid_transaction_id`).
    AlreadyPresent,
    /// A settled charge took over its pending row (counted as a modification).
    SettledPending,
}

/// Carry a [`PlaidError`] across the unit-of-work closure boundary (typed on
/// [`budget_domain::error::RepositoryError`]) without losing it. Non-repository
/// Plaid failures wrap into [`budget_domain::error::RepositoryError::Database`]
/// so the transaction rolls back and the cause surfaces.
fn plaid_err_to_repo(e: PlaidError) -> RepositoryError {
    match e {
        PlaidError::Repository(r) => r,
        other => RepositoryError::Database(other.to_string()),
    }
}

/// Settle one gathered update in memory before any write, so that every step
/// of applying it reads only committed rows. The repositories' reads go through
/// the pool, not the open unit of work, so a row written earlier in the same
/// update is invisible to a later lookup; without this a settled charge's
/// take-over is undone by the `removed` for its old pending id, which still
/// finds the row under that id and deletes it (with the user's category).
///
/// - A `modified` for a transaction `added` in this update replaces that add.
/// - Repeated events for one id keep the last.
/// - A transaction both added (or modified) and removed in this update is never
///   written: only the removal stands.
/// - A `removed` pending id that a settled transaction in this update supersedes
///   (`pending_transaction_id`) is dropped: the settled charge takes its row over.
#[must_use]
fn consolidate_update(update: PlaidSyncPage) -> PlaidSyncPage {
    let PlaidSyncPage {
        added,
        modified,
        removed,
        accounts,
        next_cursor,
        has_more,
    } = update;

    // Last event per id wins; an added id keeps its place in `added`.
    let mut added_order: Vec<String> = Vec::new();
    let mut added_by_id: HashMap<String, PlaidTransaction> = HashMap::new();
    for dto in added {
        if !added_by_id.contains_key(&dto.transaction_id) {
            added_order.push(dto.transaction_id.clone());
        }
        added_by_id.insert(dto.transaction_id.clone(), dto);
    }
    let mut modified_order: Vec<String> = Vec::new();
    let mut modified_by_id: HashMap<String, PlaidTransaction> = HashMap::new();
    for dto in modified {
        if let Some(slot) = added_by_id.get_mut(&dto.transaction_id) {
            *slot = dto;
            continue;
        }
        if !modified_by_id.contains_key(&dto.transaction_id) {
            modified_order.push(dto.transaction_id.clone());
        }
        modified_by_id.insert(dto.transaction_id.clone(), dto);
    }

    let removed_ids: HashSet<&str> = removed.iter().map(String::as_str).collect();
    let keep = |id: &String| !removed_ids.contains(id.as_str());
    let added: Vec<PlaidTransaction> = added_order
        .iter()
        .filter(|id| keep(id))
        .filter_map(|id| added_by_id.remove(id))
        .collect();
    let modified: Vec<PlaidTransaction> = modified_order
        .iter()
        .filter(|id| keep(id))
        .filter_map(|id| modified_by_id.remove(id))
        .collect();

    let taken_over: HashSet<&str> = added
        .iter()
        .chain(&modified)
        .filter(|dto| !dto.pending)
        .filter_map(|dto| dto.pending_transaction_id.as_deref())
        .collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let removed: Vec<String> = removed
        .iter()
        .filter(|id| !taken_over.contains(id.as_str()) && seen.insert(id.as_str()))
        .cloned()
        .collect();

    PlaidSyncPage {
        added,
        modified,
        removed,
        accounts,
        next_cursor,
        has_more,
    }
}

/// How many times one sync restarts its page walk when Plaid reports that data
/// changed mid-pagination, before giving up until the next sync.
const MAX_PAGINATION_RESTARTS: usize = 3;

impl SeaOrmPlaidSyncEngine {
    /// Walk `/transactions/sync` from `cursor` until `has_more` is false and
    /// return every page's events merged in order, plus the final cursor.
    ///
    /// On `TRANSACTIONS_SYNC_MUTATION_DURING_PAGINATION` Plaid's documented
    /// recovery is to restart from the cursor the walk began with; this does so
    /// up to [`MAX_PAGINATION_RESTARTS`] times.
    async fn fetch_update(
        &self,
        access_token: &str,
        cursor: Option<&str>,
    ) -> Result<(PlaidSyncPage, String), PlaidError> {
        let mut restarts = 0;
        'walk: loop {
            let mut merged = PlaidSyncPage {
                added: Vec::new(),
                modified: Vec::new(),
                removed: Vec::new(),
                accounts: Vec::new(),
                next_cursor: String::new(),
                has_more: false,
            };
            let mut next: Option<String> = cursor.map(str::to_owned);
            loop {
                let page = match self
                    .plaid
                    .transactions_sync(access_token, next.as_deref())
                    .await
                {
                    Ok(page) => page,
                    Err(PlaidError::Api(msg))
                        if msg.contains("TRANSACTIONS_SYNC_MUTATION_DURING_PAGINATION")
                            && restarts < MAX_PAGINATION_RESTARTS =>
                    {
                        restarts += 1;
                        continue 'walk;
                    }
                    Err(e) => return Err(e),
                };
                merged.added.extend(page.added);
                merged.modified.extend(page.modified);
                merged.removed.extend(page.removed);
                merged.accounts.extend(page.accounts);
                if !page.has_more {
                    merged.next_cursor.clone_from(&page.next_cursor);
                    return Ok((merged, page.next_cursor));
                }
                next = Some(page.next_cursor);
            }
        }
    }
}

#[async_trait]
impl PlaidSyncEngine for SeaOrmPlaidSyncEngine {
    // One linear fetch -> apply -> cursor sequence; splitting it would scatter the steps without making it clearer.
    #[allow(clippy::too_many_lines)]
    async fn sync_item(
        &self,
        item_id: PlaidItemId,
        user_id: UserId,
        access_token: &str,
        tracking_start_date: NaiveDate,
        today: NaiveDate,
    ) -> Result<SyncSummary, PlaidError> {
        let mut summary = SyncSummary::default();

        // ---- 1. Cursor sync: gather the whole update, then apply it once ----
        // Plaid does not guarantee that a pending charge's `removed` event and its
        // settled `added` event share a page, only that both land in the same
        // update. Applying page by page could delete a triaged pending row before
        // its settled charge arrives to take it over (losing the category), so all
        // pages up to `has_more == false` are gathered and applied in one unit of
        // work with the final cursor (SERVICE-TX-1).
        let start_cursor = self.applier.plaid_items.get_sync_cursor(item_id).await?;
        let (update, next_cursor) = self
            .fetch_update(access_token, start_cursor.as_deref())
            .await?;
        let update = consolidate_update(update);
        // Charges entered before the switch (Paste Pending, a cutover-day CSV)
        // are taken over by their Plaid twins rather than counted twice
        // (docs/PLAID_SYNC_DESIGN.md §2.10). Planned on committed rows, before
        // any write.
        let pre_plaid = self
            .applier
            .pre_plaid_rows(user_id, tracking_start_date)
            .await?;
        let adoptions = self
            .applier
            .plan_adoptions(user_id, &update, &pre_plaid)
            .await?;
        let taken: HashSet<String> = adoptions
            .iter()
            .map(|a| a.plaid_transaction_id.clone())
            .collect();
        let update = pre_plaid::without_adopted(update, &taken);
        let applier = Arc::clone(&self.applier);
        let update_summary = self
            .uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    let mut s = SyncSummary::default();
                    let mut changes: Vec<PageChange> = Vec::new();
                    for adoption in &adoptions {
                        applier
                            .apply_adoption(adoption, uow, &mut changes)
                            .await
                            .map_err(plaid_err_to_repo)?;
                        s.adopted += 1;
                    }
                    for dto in &update.added {
                        match applier
                            .apply_added(user_id, dto, tracking_start_date, uow, &mut changes)
                            .await
                            .map_err(plaid_err_to_repo)?
                        {
                            AddedOutcome::Inserted => s.added += 1,
                            AddedOutcome::SettledPending => s.modified += 1,
                            AddedOutcome::SkippedPreGenesis => s.skipped_pre_genesis += 1,
                            AddedOutcome::AlreadyPresent => {}
                        }
                    }
                    for dto in &update.modified {
                        if applier
                            .apply_modified(user_id, dto, tracking_start_date, uow, &mut changes)
                            .await
                            .map_err(plaid_err_to_repo)?
                        {
                            s.modified += 1;
                        }
                    }
                    for removed_id in &update.removed {
                        if applier
                            .apply_removed(removed_id, uow, &mut changes)
                            .await
                            .map_err(plaid_err_to_repo)?
                        {
                            s.removed += 1;
                        }
                    }
                    applier.post_carryover_correction(&changes, uow).await?;
                    applier
                        .plaid_items
                        .update_sync_cursor(item_id, &next_cursor, Some(uow))
                        .await?;
                    Ok(s)
                })
            })
            .await?;
        summary.merge(update_summary);

        // ---- 2. Rolling 30-day reconcile (SPEC §6, BUDGET-CUTOVER-1) -------
        // Re-pull a fresh full sync (cursor = None) and re-apply only rows in
        // [lower_bound, today] as `modified` upserts, catching amount/category/
        // pending drift the incremental stream missed. The lower-bound clamp is
        // the cutover guard.
        let lower_bound = Self::reconcile_lower_bound(today, tracking_start_date);
        let (reconcile_page, _) = self.fetch_update(access_token, None).await?;
        let in_window: Vec<PlaidTransaction> = reconcile_page
            .added
            .into_iter()
            .chain(reconcile_page.modified)
            .filter(|t| t.date >= lower_bound && t.date <= today)
            .collect();
        if !in_window.is_empty() {
            let count = in_window.len();
            let applier = Arc::clone(&self.applier);
            self.uow
                .run(move |uow: &dyn UnitOfWork| {
                    Box::pin(async move {
                        let mut changes: Vec<PageChange> = Vec::new();
                        for dto in &in_window {
                            applier
                                .apply_modified(
                                    user_id,
                                    dto,
                                    tracking_start_date,
                                    uow,
                                    &mut changes,
                                )
                                .await
                                .map_err(plaid_err_to_repo)?;
                        }
                        applier.post_carryover_correction(&changes, uow).await?;
                        Ok(())
                    })
                })
                .await?;
            summary.reconciled += count;
        }

        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconcile_lower_bound_clamps_to_tracking_start() {
        // tracking_start within the last 30 days -> clamp to it (cutover guard).
        let today = NaiveDate::from_ymd_opt(2026, 6, 8).unwrap_or(NaiveDate::MIN);
        let tsd = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap_or(NaiveDate::MIN);
        let bound = SeaOrmPlaidSyncEngine::reconcile_lower_bound(today, tsd);
        assert_eq!(bound, tsd, "clamp to tracking_start when it is more recent");
    }

    #[test]
    fn reconcile_lower_bound_is_thirty_days_when_tracking_start_is_old() {
        let today = NaiveDate::from_ymd_opt(2026, 6, 8).unwrap_or(NaiveDate::MIN);
        let tsd = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap_or(NaiveDate::MIN);
        let bound = SeaOrmPlaidSyncEngine::reconcile_lower_bound(today, tsd);
        assert_eq!(
            bound,
            NaiveDate::from_ymd_opt(2026, 5, 9).unwrap_or(NaiveDate::MIN),
            "30 days back when tracking_start is older than that"
        );
    }

    fn dto(id: &str, pending: bool, pending_id: Option<&str>) -> PlaidTransaction {
        PlaidTransaction {
            transaction_id: id.to_owned(),
            account_id: "acct".to_owned(),
            amount: rust_decimal::Decimal::new(1000, 2),
            date: NaiveDate::from_ymd_opt(2026, 6, 5).unwrap_or(NaiveDate::MIN),
            name: format!("m-{id}"),
            pending,
            pending_transaction_id: pending_id.map(str::to_owned),
            plaid_category: None,
        }
    }

    fn update(
        added: Vec<PlaidTransaction>,
        modified: Vec<PlaidTransaction>,
        removed: &[&str],
    ) -> PlaidSyncPage {
        PlaidSyncPage {
            added,
            modified,
            removed: removed.iter().map(|r| (*r).to_owned()).collect(),
            accounts: vec![],
            next_cursor: "c".to_owned(),
            has_more: false,
        }
    }

    fn ids(rows: &[PlaidTransaction]) -> Vec<&str> {
        rows.iter().map(|r| r.transaction_id.as_str()).collect()
    }

    #[test]
    fn a_settled_charge_keeps_its_pending_row_from_the_removal() {
        // Plaid: removed(p-1) + added(s-1 linked to p-1). The removal must not
        // run, or it deletes the row the settled charge just took over.
        let out = consolidate_update(update(
            vec![dto("s-1", false, Some("p-1"))],
            vec![],
            &["p-1", "x-9"],
        ));
        assert_eq!(ids(&out.added), vec!["s-1"]);
        assert_eq!(out.removed, vec!["x-9".to_owned()]);
    }

    #[test]
    fn a_charge_added_and_removed_in_one_update_is_never_written() {
        let out = consolidate_update(update(
            vec![dto("p-1", true, None), dto("a-1", false, None)],
            vec![dto("p-1", true, None)],
            &["p-1"],
        ));
        assert_eq!(ids(&out.added), vec!["a-1"]);
        assert!(out.modified.is_empty());
        assert_eq!(out.removed, vec!["p-1".to_owned()]);
    }

    #[test]
    fn a_modify_of_a_new_charge_folds_into_its_add() {
        let mut later = dto("a-1", false, None);
        later.amount = rust_decimal::Decimal::new(1250, 2);
        let out = consolidate_update(update(
            vec![dto("a-1", true, None), dto("b-1", false, None)],
            vec![later, dto("m-1", false, None), dto("m-1", false, None)],
            &[],
        ));
        assert_eq!(ids(&out.added), vec!["a-1", "b-1"], "order kept");
        assert_eq!(out.added[0].amount, rust_decimal::Decimal::new(1250, 2));
        assert!(!out.added[0].pending, "the latest facts win");
        assert_eq!(ids(&out.modified), vec!["m-1"], "repeats collapse");
    }

    #[test]
    fn status_maps_from_pending_flag() {
        assert_eq!(SyncApplier::status_for(true), TransactionStatus::Pending);
        assert_eq!(SyncApplier::status_for(false), TransactionStatus::Settled);
    }
}
