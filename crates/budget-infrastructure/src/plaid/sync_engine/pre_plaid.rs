//! Hand charges entered before the switch to Plaid over to their Plaid
//! transactions (`docs/PLAID_SYNC_DESIGN.md` §2.10, `BUDGET-NO-DOUBLE-CHARGE-1`).
//!
//! When the Ledger moves from CSV to Plaid, some charges are already in the
//! ledger without a Plaid id:
//!
//! - **Open pending charges** (Paste Pending, or CSV pending rows). In CSV mode a
//!   later CSV import closed them; CSV is blocked in Plaid mode, so Plaid must.
//!   Their Plaid twin may be dated before the cutover (and so skipped) or may post
//!   after it (and so arrive as a brand-new row): either way the charge would be
//!   counted twice, or the pending row would never close.
//! - **Settled rows dated on the cutover day** (a CSV imported the morning of the
//!   switch). Plaid imports that day too.
//!
//! Each sync matches these rows against the Plaid transactions in the update with
//! the same deterministic scorer triage uses ([`suggest_pending_matches`]); a
//! matched Plaid transaction takes the row over in place (same row id, Plaid's raw
//! facts and id, every user decision kept), whatever its date. A pending Plaid
//! transaction that takes over a row later settles through the normal
//! `pending_transaction_id` take-over.
//!
//! Rows no Plaid transaction matches are left alone: they carry no account (Paste
//! Pending rows), so the engine cannot tell whether Plaid covers them. The
//! `/pending` page lists them for the user to remove.

use std::collections::{HashMap, HashSet};

use budget_domain::enums::TransactionStatus;
use budget_domain::ids::{TransactionId, UserId};
use budget_domain::pending_match::{
    MAX_DAYS_PENDING_AFTER, MAX_DAYS_PENDING_BEFORE, MERCHANT_MAX_SCORE, MatchCandidate,
    merchant_overlap_score, suggest_pending_matches,
};
use budget_domain::plaid_api::{PlaidError, PlaidSyncPage};
use budget_domain::transaction::Transaction;
use budget_domain::uow::UnitOfWork;
use chrono::{Duration, NaiveDate};

use super::{PageChange, SyncApplier};

/// A Plaid transaction taking over a row entered before the switch.
pub(super) struct Adoption {
    /// The Plaid transaction id (removed from the update before it is applied).
    pub(super) plaid_transaction_id: String,
    /// The row as stored before the take-over.
    pub(super) before: Transaction,
    /// The row to save: Plaid's raw facts under the stored row's id, with every
    /// user decision kept.
    pub(super) after: Transaction,
}

/// Whether `row` is a charge entered outside Plaid that Plaid may take over: no
/// Plaid id (a CSV import's `csv:` duplicate-check key is not one), not created
/// from a forwarded email (an account Plaid does not cover), not a system row
/// (rollover, carryover correction, fund draw), and
/// either still pending or settled on the cutover day itself.
#[must_use]
pub(super) fn is_pre_plaid_charge(row: &Transaction, cutover: NaiveDate) -> bool {
    row.is_pre_plaid_pending()
        || (row.status == TransactionStatus::Settled
            && row.date == cutover
            && !row.carries_plaid_id()
            && !row.came_from_email()
            && !row.is_carryover()
            && !row.is_fund_draw)
}

impl SyncApplier {
    /// The rows entered outside Plaid that a Plaid transaction may take over (see
    /// [`is_pre_plaid_charge`]): every open pending charge, plus the settled rows
    /// dated on `cutover`.
    pub(super) async fn pre_plaid_rows(
        &self,
        user_id: UserId,
        cutover: NaiveDate,
    ) -> Result<Vec<Transaction>, PlaidError> {
        let mut rows: Vec<Transaction> = self
            .transactions
            .list_open_pending_charges(user_id)
            .await?
            .into_iter()
            .filter(|t| is_pre_plaid_charge(t, cutover))
            .collect();
        if let Some(month_id) = self.resolve_month(user_id, cutover).await? {
            rows.extend(
                self.transactions
                    .list_for_month(month_id)
                    .await?
                    .into_iter()
                    .filter(|t| t.status == TransactionStatus::Settled)
                    .filter(|t| is_pre_plaid_charge(t, cutover)),
            );
        }
        Ok(rows)
    }

    /// Pair each pre-Plaid row with the Plaid transaction in `update` that takes
    /// it over, if any.
    ///
    /// - A pending row may be taken over by any new Plaid transaction (pending or
    ///   settled) the triage scorer pairs with it, one to one.
    /// - A settled cutover-day row may be taken over only by a settled Plaid
    ///   transaction with the exact amount, dated within a day, whose merchant
    ///   words overlap. Cash entered by hand on that day must not merge with a
    ///   card charge of the same amount.
    ///
    /// Only Plaid transactions new to the ledger are considered: not already
    /// stored, and not settling a pending row already stored (those take over
    /// their own pending row).
    pub(super) async fn plan_adoptions(
        &self,
        user_id: UserId,
        update: &PlaidSyncPage,
        pre_plaid: &[Transaction],
    ) -> Result<Vec<Adoption>, PlaidError> {
        let (Some(earliest), Some(latest)) = (
            pre_plaid.iter().map(|t| t.date).min(),
            pre_plaid.iter().map(|t| t.date).max(),
        ) else {
            return Ok(Vec::new());
        };
        // The scorer's own window: a charge settles up to 14 days after the open
        // row and may be dated up to 5 days before it.
        let lower = earliest - Duration::days(MAX_DAYS_PENDING_AFTER);
        let upper = latest + Duration::days(MAX_DAYS_PENDING_BEFORE);

        // The Plaid side, built as ledger rows (the single sign flip,
        // BUDGET-PLAID-SIGN-1) under throwaway ids.
        let mut plaid_rows: Vec<(String, Transaction)> = Vec::new();
        for dto in update.added.iter().chain(&update.modified) {
            if dto.date < lower || dto.date > upper {
                continue;
            }
            if self
                .transactions
                .find_by_plaid_transaction_id(&dto.transaction_id)
                .await?
                .is_some()
                || self.superseded_pending(dto).await?.is_some()
            {
                continue;
            }
            // No month row for that date (before day 1): never a match.
            let Ok(row) = self
                .build_row(user_id, dto, TransactionId::generate())
                .await
            else {
                continue;
            };
            plaid_rows.push((dto.transaction_id.clone(), row));
        }

        let open_pending: Vec<MatchCandidate> = pre_plaid
            .iter()
            .filter(|t| t.status == TransactionStatus::Pending)
            .map(MatchCandidate::from)
            .collect();
        let plaid_candidates: Vec<MatchCandidate> = plaid_rows
            .iter()
            .map(|(_, row)| MatchCandidate::from(row))
            .collect();
        let mut pairs: HashMap<TransactionId, TransactionId> =
            suggest_pending_matches(&plaid_candidates, &open_pending);
        // The triage matcher only suggests; here the pairing is applied without
        // review. A pair with a different amount (a tip, a currency hold) is kept
        // only when every merchant word matches. Seen in the Sandbox run: a
        // pasted "AMAZON RETAIL" $8.82 was paired with an unrelated
        // "Amazon.com*..." $11.28, moving the user's category onto another
        // purchase. Exact-amount pairs are unaffected.
        let by_candidate: HashMap<TransactionId, &MatchCandidate> = plaid_candidates
            .iter()
            .chain(&open_pending)
            .map(|c| (c.id, c))
            .collect();
        pairs.retain(|plaid_id, open_id| {
            let (Some(plaid), Some(open)) = (by_candidate.get(plaid_id), by_candidate.get(open_id))
            else {
                return false;
            };
            plaid.amount.abs().round_to_cents() == open.amount.abs().round_to_cents()
                || merchant_overlap_score(&plaid.description, &open.description)
                    == MERCHANT_MAX_SCORE
        });

        let mut used: HashSet<TransactionId> = pairs.keys().copied().collect();
        let mut cutover_day: Vec<&Transaction> = pre_plaid
            .iter()
            .filter(|t| t.status == TransactionStatus::Settled)
            .collect();
        cutover_day.sort_by_key(|t| t.id.to_string());
        for row in cutover_day {
            let twin = plaid_rows.iter().find(|(_, plaid)| {
                !used.contains(&plaid.id)
                    && plaid.status == TransactionStatus::Settled
                    && plaid.amount == row.amount
                    && (plaid.date - row.date).num_days().abs() <= 1
                    && merchant_overlap_score(&plaid.description, &row.description) > 0
            });
            if let Some((_, plaid)) = twin {
                used.insert(plaid.id);
                pairs.insert(plaid.id, row.id);
            }
        }

        let by_id: HashMap<TransactionId, &Transaction> =
            pre_plaid.iter().map(|t| (t.id, t)).collect();
        let mut adoptions = Vec::new();
        for (plaid_transaction_id, plaid) in plaid_rows {
            let Some(before) = pairs.get(&plaid.id).and_then(|id| by_id.get(id)) else {
                continue;
            };
            let mut after = plaid;
            after.id = before.id;
            Self::keep_user_decisions(&mut after, before);
            adoptions.push(Adoption {
                plaid_transaction_id,
                before: (*before).clone(),
                after,
            });
        }
        Ok(adoptions)
    }

    /// Save one take-over inside the update's unit of work and record it for the
    /// carryover check.
    pub(super) async fn apply_adoption(
        &self,
        adoption: &Adoption,
        uow: &dyn UnitOfWork,
        changes: &mut Vec<PageChange>,
    ) -> Result<(), PlaidError> {
        self.transactions.save(&adoption.after, Some(uow)).await?;
        if Self::moves_month_math(&adoption.before, &adoption.after) {
            changes.push(PageChange::Rewritten {
                before: adoption.before.clone(),
                after: Box::new(adoption.after.clone()),
            });
        }
        Ok(())
    }
}

/// `update` without the Plaid transactions in `taken`, which took over existing
/// rows and must not also be inserted.
#[must_use]
pub(super) fn without_adopted(mut update: PlaidSyncPage, taken: &HashSet<String>) -> PlaidSyncPage {
    update.added.retain(|t| !taken.contains(&t.transaction_id));
    update
        .modified
        .retain(|t| !taken.contains(&t.transaction_id));
    update
}
