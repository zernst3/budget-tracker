//! Pending-triage use case (`SPEC §7`, BACKEND-3).
//!
//! The "Pull -> Pending -> triage" intake flow. A manual Plaid Pull
//! ([`crate::plaid_sync::PlaidSyncService::sync_user`]) lands new SETTLED bank
//! charges; the ones that are not yet categorized (`status = 'settled'` AND
//! `category_id IS NULL`) form the triage inbox ([`TriageService::pending_inbox`]).
//! Plaid `pending` credit-card charges (`status = 'pending'`, `SPEC §4.4`) carry a
//! different status and never enter the inbox.
//!
//! ## Atomic triage (`SERVICE-TX-1`, `BUDGET-NO-DOUBLE-CHARGE-1`)
//!
//! [`TriageService::triage`] applies, for ONE pending transaction, in ONE unit of
//! work:
//!   1. set its **category**,
//!   2. set its optional **comment**, and
//!   3. apply exactly ONE [`Treatment`] — the three `SPEC §4.9` settlement paths:
//!      - [`Treatment::PayFromSavings`] — a fund DRAW from a savings/surplus fund
//!        (the money was pre-saved; `BUDGET-NO-DOUBLE-CHARGE-1` — not re-charged),
//!      - [`Treatment::SpreadOverMonths`] — buffer-financed: the full price is
//!        tracked now (zero net month impact) and a `repayment_obligation` (D7)
//!        amortizes it over N compulsory installments,
//!      - [`Treatment::PayDirectly`] — a normal in-month expense (the DEFAULT and
//!        most common case): the row simply becomes a counting expense once it has
//!        a category.
//!
//! Because the category/comment edit and the treatment commit together, a triage
//! either fully applies or not at all. After it succeeds the row has a
//! `category_id`, so it LEAVES the inbox (the next [`Self::pending_inbox`] read no
//! longer returns it) and appears in the month ledger on its transaction date.
//!
//! The money math is NOT re-implemented here: treatments (a) and (b) delegate to
//! [`crate::fund::FundService::prepare_existing_fund_draw`] /
//! [`crate::fund::FundService::prepare_existing_buffer_finance`], which are the same
//! fund-draw / obligation arithmetic the large-purchase create-path uses. Treatment
//! (c) needs no fund and is a plain category + comment edit (the row's own amount is
//! the in-month expense).

use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::carryover::{CarryoverService, RowChange};

use budget_domain::error::DomainError;
use budget_domain::ids::{CategoryId, FundId, TransactionId, UserId};
use budget_domain::repositories::TransactionRepository;
use budget_domain::transaction::Transaction;
use budget_domain::uow::{UnitOfWork, UowProvider, UowProviderExt};

use crate::fund::FundService;

pub use budget_domain::pending_match;

pub mod pre_plaid;
pub mod split_hold;

impl From<&PendingTransaction> for pending_match::MatchCandidate {
    fn from(p: &PendingTransaction) -> Self {
        Self {
            id: p.id,
            date: p.date,
            amount: p.amount,
            description: p.description.clone(),
            // An inbox row is untriaged, so never a transfer yet.
            is_transfer: false,
        }
    }
}

/// One pending-inbox row (`SPEC §7`): a settled, not-yet-categorized bank charge
/// awaiting triage. Carries exactly the fields the triage UI needs to present the
/// choice.
// The bool flags are independent facts, not a state machine, so separate fields are clearest.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTransaction {
    /// Stable transaction id — the triage target.
    pub id: TransactionId,
    /// Transaction date (the day it settled).
    pub date: chrono::NaiveDate,
    /// Signed amount (`Money`; negative = expense). The treatment math uses its
    /// magnitude.
    pub amount: budget_domain::money::Money,
    /// Plaid / merchant description (read-only).
    pub description: String,
    /// The account the charge is on, if linked (`None` for a manual/unlinked row).
    pub account_id: Option<budget_domain::ids::AccountId>,
    /// `BUDGET-TRANSFER-EXCLUDE-1` / `SPEC §4.11` D10 — the transfer AUTO-SUGGEST
    /// flag. `true` when this row's captured `plaid_category` (Plaid's
    /// `personal_finance_category.detailed`) indicates a credit-card payment or an
    /// account-to-account transfer
    /// ([`budget_domain::plaid_category_suggests_transfer`]). When `true`, the triage
    /// UI pre-selects the [`Treatment::Transfer`] treatment for the user to confirm.
    ///
    /// SUGGESTION ONLY: it is computed (read-only) from `plaid_category`, NOT a stored
    /// fact, and triage NEVER auto-sets `is_transfer` from it — the user confirms or
    /// overrides, so a Plaid mis-tag can never silently mutate budget math. A manual /
    /// unlinked row, or a Plaid row with no transfer-indicating category, is `false`.
    pub suggested_transfer: bool,
    /// `BUDGET-POINTS-INCOME-1` / `SPEC §4.12` — the income AUTO-SUGGEST flag. `true`
    /// when this row's captured `plaid_category` indicates a credit-card points /
    /// cashback redemption or Plaid's miscellaneous-income leaf
    /// ([`budget_domain::plaid_category_suggests_income`]). When `true`, the triage UI
    /// pre-selects the [`Treatment::CountAsIncome`] treatment for the user to confirm.
    ///
    /// SUGGESTION ONLY, exactly like [`Self::suggested_transfer`]: computed from
    /// `plaid_category`, never a stored fact, and triage never auto-sets `income_kind`
    /// from it — the user confirms or overrides. A row can never suggest BOTH income
    /// and transfer (the two predicates match disjoint Plaid taxonomies); if a future
    /// Plaid tag matched both, the UI treats transfer as the safer default and the user
    /// still confirms.
    pub suggested_income: bool,
    /// `true` when this inbox row is an unposted `Pending` bank charge (vs a
    /// closed `Settled` transaction), so the UI can badge it clearly.
    pub is_pending: bool,
    /// `true` when this row is one part of a split payment
    /// (`docs/PLAID_SYNC_DESIGN.md` §2.11), so the UI offers "Undo split".
    pub is_split_part: bool,
}

impl From<&Transaction> for PendingTransaction {
    fn from(t: &Transaction) -> Self {
        Self {
            id: t.id,
            date: t.date,
            amount: t.amount,
            description: t.description.clone(),
            account_id: t.account_id,
            // SPEC §4.11 D10: compute the suggestion from the captured Plaid category
            // OR common credit-card autopay/payment descriptions. Suggestion only;
            // never auto-writes `is_transfer` (the user confirms at triage).
            suggested_transfer: t
                .plaid_category
                .as_deref()
                .is_some_and(budget_domain::plaid_category_suggests_transfer)
                || description_suggests_transfer(&t.description),
            // SPEC §4.12 / BUDGET-POINTS-INCOME-1: compute the income suggestion from
            // the captured Plaid category (None -> false). Suggestion only; it never
            // writes income_kind (the user confirms at triage).
            suggested_income: t
                .plaid_category
                .as_deref()
                .is_some_and(budget_domain::plaid_category_suggests_income),
            is_pending: t.status == budget_domain::enums::TransactionStatus::Pending,
            is_split_part: t.is_split_part(),
        }
    }
}

/// Deterministic description-based transfer/card-payment hint (suggestion only,
/// never auto-applied) so rows like `"Automatic Payment"` or `"AUTOPAY"` pre-
/// select `Transfer / card payment` on `/pending`.
#[must_use]
fn description_suggests_transfer(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    [
        "automatic payment",
        "autopay",
        "payment thank you",
        "payment - thank you",
        "online payment",
        "credit crd",
        "card payment",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// The treatment applied to a pending transaction at triage (`SPEC §7` / `§4.8` /
/// `§4.9` / `§4.11` / `§4.12`): exactly one of the six settlement paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Treatment {
    /// (a) Pay from a savings accrual — a fund DRAW from a savings/surplus fund.
    /// The pre-saved money covers it, so the charge is NOT re-charged against the
    /// month (`BUDGET-NO-DOUBLE-CHARGE-1`).
    PayFromSavings {
        /// The savings/surplus fund to draw down.
        fund_id: FundId,
    },
    /// (b) Spread over the next few months — buffer-financed (D7). The full price
    /// is tracked now with zero net month impact; a `repayment_obligation`
    /// amortizes it over `months` compulsory installments that flow into the buffer.
    SpreadOverMonths {
        /// The buffer fund fronting the cash (`compulsory_repayment = true`).
        fund_id: FundId,
        /// Number of compulsory monthly installments.
        months: i32,
    },
    /// (c) Pay directly through the budget — a normal in-month expense. The DEFAULT
    /// and most common case: the row's own amount is the expense; no fund involved.
    PayDirectly,
    /// (d) Transfer / card payment — NOT an expense (`BUDGET-TRANSFER-EXCLUDE-1`,
    /// `SPEC §4.11` D10). The row is an internal account movement (a credit-card
    /// payment, a checking↔savings transfer), not spending or income. It sets
    /// `is_transfer = true` and is then TRACKED but EXCLUDED from budget math on
    /// BOTH legs (the funding-account outflow AND the destination-account inflow) via
    /// the single [`counts_in_month_expense_remaining`] predicate and its SQL-aggregate
    /// mirrors. It requires NO category (the `is_transfer` flag, not a category, is
    /// what removes the row from the inbox) and touches NO fund or obligation (it is
    /// not a fund draw or a financing). Auto-suggested from
    /// [`PendingTransaction::suggested_transfer`] but NEVER auto-applied — the user
    /// confirms.
    ///
    /// [`counts_in_month_expense_remaining`]: budget_domain::predicates::counts_in_month_expense_remaining
    Transfer,
    /// (e) Count as income — a points / cashback redemption or other unplanned
    /// inflow (`BUDGET-POINTS-INCOME-1`, `SPEC §4.12`). Structurally parallel to
    /// [`Treatment::Transfer`]: it assigns NO category and touches NO fund/obligation,
    /// but instead of excluding the row it marks it an income flow by setting
    /// `income_kind = New`. The row is then EXCLUDED from the expense-remaining sum
    /// (`!txn.is_income()` in [`counts_in_month_expense_remaining`]) and INCLUDED in
    /// the month's `actual_income`, so it nets into the rolling Other by the `D5`
    /// formula (`net = (actual_income - expected_income) + Σ expense remaining`),
    /// counted exactly once. It removes the row from the inbox via
    /// `income_kind IS NOT NULL` (not a category).
    ///
    /// REQUIRES a positive (inflow) amount — marking an outflow as income is rejected
    /// (`DomainError::Invariant`). Auto-suggested from
    /// [`PendingTransaction::suggested_income`] but NEVER auto-applied — the user
    /// confirms.
    ///
    /// [`counts_in_month_expense_remaining`]: budget_domain::predicates::counts_in_month_expense_remaining
    CountAsIncome,
    /// (f) Paycheck / budgeted income (`SPEC §4.8`). Marks the positive inflow
    /// with `income_kind = Budgeted` so it reconciles against `expected_income`
    /// at month rollover (`actual_income - expected_income`) and is NEVER
    /// double-counted as unexpected income. Assigns no category and touches no
    /// fund or obligation; requires a strictly positive amount.
    BudgetedIncome,
}

/// The input to one atomic triage action (`SPEC §7` / `§4.11`).
#[derive(Debug, Clone)]
pub struct TriageInput {
    /// The pending transaction being triaged.
    pub transaction_id: TransactionId,
    /// The category to assign. REQUIRED for the three expense treatments
    /// ([`Treatment::PayDirectly`], [`Treatment::PayFromSavings`],
    /// [`Treatment::SpreadOverMonths`]) — categorizing is what removes the row from
    /// the inbox for those. It is `None` for [`Treatment::Transfer`] and
    /// [`Treatment::CountAsIncome`], which remove the row from the inbox by setting
    /// `is_transfer = true` / `income_kind = New` instead of by categorizing
    /// (`SPEC §4.11` / `§4.12`); a category supplied alongside either is ignored.
    pub category_id: Option<CategoryId>,
    /// An optional free-text comment (`transactions.comment`, `SPEC §5`/`§7`).
    pub comment: Option<String>,
    /// The single treatment to apply.
    pub treatment: Treatment,
    /// The open charge this closed row settles, if any (`BUDGET-NO-DOUBLE-CHARGE-1`,
    /// CSV / Local mode): a `Pending` row (deleted in the same unit of work, exactly
    /// as Plaid's `drop_superseded_pending` does on settlement) or an unmatched
    /// `Expected` placeholder (linked via `matched_transaction_id`,
    /// `BUDGET-SETTLE-ON-MATCH-1`). Only a `Settled` row may settle another charge.
    pub settles_pending_id: Option<TransactionId>,
}

/// What triaging a closed row does to the open charge it settles. Resolved and
/// validated BEFORE the unit of work so the closure only persists.
#[derive(Debug, Clone)]
enum PendingSettlement {
    /// Delete the superseded `Pending` row (kept whole for the carryover check).
    DeletePending(Box<Transaction>),
    /// Save the `Expected` placeholder, now linked to the closed row.
    LinkExpected {
        /// The placeholder as stored (unmatched).
        before: Box<Transaction>,
        /// The placeholder linked to the closed row.
        after: Box<Transaction>,
    },
}

impl PendingSettlement {
    /// Persist this settlement inside the caller's unit of work.
    async fn apply(
        &self,
        transactions: &dyn TransactionRepository,
        uow: &dyn UnitOfWork,
    ) -> Result<(), budget_domain::RepositoryError> {
        match self {
            Self::DeletePending(pending) => transactions.delete(pending.id, Some(uow)).await,
            Self::LinkExpected { after, .. } => transactions.save(after, Some(uow)).await,
        }
    }

    /// This settlement as a row change, for the carryover correction.
    fn row_change(&self) -> RowChange<'_> {
        match self {
            Self::DeletePending(pending) => RowChange::Deleted(pending),
            Self::LinkExpected { before, after } => RowChange::Rewritten {
                before,
                after,
                after_buffer_financed: false,
            },
        }
    }
}

/// The outcome of a successful triage (`SPEC §7`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageOutcome {
    /// The triaged transaction id.
    pub transaction_id: TransactionId,
    /// The obligation created when the treatment was
    /// [`Treatment::SpreadOverMonths`]; `None` for the other treatments.
    pub obligation_id: Option<budget_domain::ids::RepaymentObligationId>,
}

/// Pending-triage use case (`SPEC §7`).
///
/// Holds `Arc<dyn _>` collaborators (`SERVICE-DI-1`); no `db.*` lives here
/// (`ARCH-STRICT-LAYERING-1`). The atomic triage runs in one [`UowProvider`]
/// closure (`SERVICE-TX-1`). The fund treatments reuse [`FundService`]'s money math
/// rather than re-deriving it.
pub struct TriageService {
    transactions: Arc<dyn TransactionRepository>,
    funds: Arc<FundService>,
    uow: Arc<dyn UowProvider>,
    carryover: Arc<CarryoverService>,
}

impl TriageService {
    /// Wire the service from its collaborators (`SERVICE-DI-1`).
    #[must_use]
    pub fn new(
        transactions: Arc<dyn TransactionRepository>,
        funds: Arc<FundService>,
        uow: Arc<dyn UowProvider>,
        carryover: Arc<CarryoverService>,
    ) -> Self {
        Self {
            transactions,
            funds,
            uow,
            carryover,
        }
    }

    /// The carryover correction this triage needs (`BUDGET-ROLLOVER-INTEGRITY-1`,
    /// `BUDGET-NO-DOUBLE-CHARGE-1`): when the triaged row or the charge it settles
    /// lives in a month whose leftover was already carried forward, the difference
    /// is posted once in the current month. `None` when every month is running.
    async fn carryover_correction(
        &self,
        before: &Transaction,
        after: &Transaction,
        after_buffer_financed: bool,
        settlement: Option<&PendingSettlement>,
        now: DateTime<Utc>,
    ) -> Result<Option<Transaction>, DomainError> {
        let mut changes = vec![RowChange::Rewritten {
            before,
            after,
            after_buffer_financed,
        }];
        if let Some(settlement) = settlement {
            changes.push(settlement.row_change());
        }
        let reason = format!(
            "Carries forward \"{}\" ({}): it changed a month whose leftover had already \
             rolled into later months, so the charge is counted exactly once.",
            after.description, after.date
        );
        self.carryover.correction_for(&changes, &reason, now).await
    }

    /// The triage inbox for `user_id` (`SPEC §7`): every settled, not-yet-
    /// categorized transaction (`status = 'settled'` AND `category_id IS NULL`),
    /// oldest first.
    ///
    /// Plaid `pending` charges (`SPEC §4.4`) carry `status = 'pending'` and so are
    /// excluded by construction — they never appear here.
    ///
    /// # Errors
    /// [`DomainError`] on any persistence failure.
    pub async fn pending_inbox(
        &self,
        user_id: UserId,
    ) -> Result<Vec<PendingTransaction>, DomainError> {
        let rows = self.transactions.list_pending_inbox(user_id).await?;
        Ok(rows.iter().map(PendingTransaction::from).collect())
    }

    /// All funds for `user_id` (`SPEC §4.9`): the buffer pool and any surplus
    /// funds. The triage UI offers these as the targets for the two fund-backed
    /// treatments — `PayFromSavings` (draw any fund) and `SpreadOverMonths` (which
    /// requires a `Buffer` fund). The service does not pre-filter by kind here: the
    /// treatment-time validation in [`crate::fund::FundService`] enforces the
    /// kind rule, and surfacing all funds lets the UI label each one's kind.
    ///
    /// # Errors
    /// [`DomainError`] on any persistence failure.
    pub async fn list_funds(
        &self,
        user_id: UserId,
    ) -> Result<Vec<budget_domain::Fund>, DomainError> {
        Ok(self.funds.fund_repo().list_for_user(user_id).await?)
    }

    /// Every open charge a closed row could settle for `user_id`: `Pending` rows and
    /// unmatched `Expected` placeholders (see
    /// [`TransactionRepository::list_open_pending_charges`]), oldest first.
    ///
    /// # Errors
    /// [`DomainError`] on any persistence failure.
    pub async fn open_pending_charges(
        &self,
        user_id: UserId,
    ) -> Result<Vec<Transaction>, DomainError> {
        Ok(self.transactions.list_open_pending_charges(user_id).await?)
    }

    /// Validate that `closed` may settle `pending_id` and build the settlement.
    ///
    /// Guards (`BUDGET-NO-DOUBLE-CHARGE-1`):
    ///   - only a `Settled` row settles another charge, and never itself;
    ///   - the target must exist and belong to the same user;
    ///   - a `Pending` target must not be a rollover / fund draw / spread purchase
    ///     (deleting it would orphan the fund movement or its obligation);
    ///   - an `Expected` target must be unmatched, and the closed row must not already
    ///     be claimed by another placeholder.
    async fn resolve_pending_settlement(
        &self,
        closed: &Transaction,
        pending_id: TransactionId,
        now: DateTime<Utc>,
    ) -> Result<PendingSettlement, DomainError> {
        use budget_domain::enums::TransactionStatus;

        if closed.status != TransactionStatus::Settled {
            return Err(DomainError::IllegalState(
                "only a closed (settled) transaction can settle a pending charge".to_owned(),
            ));
        }
        if pending_id == closed.id {
            return Err(DomainError::Invariant(
                "a transaction cannot settle itself".to_owned(),
            ));
        }
        let target = self
            .transactions
            .find_by_id(pending_id)
            .await?
            .filter(|t| t.user_id == closed.user_id)
            .ok_or_else(|| {
                DomainError::Invariant(format!("pending charge {pending_id} not found"))
            })?;

        match target.status {
            TransactionStatus::Pending => {
                if target.is_carryover() || target.is_fund_draw {
                    return Err(DomainError::IllegalState(
                        "that pending charge was paid from a fund; delete it from the ledger \
                         instead of settling it here"
                            .to_owned(),
                    ));
                }
                if self
                    .funds
                    .fund_repo()
                    .find_obligation_for_transaction(target.id)
                    .await?
                    .is_some()
                {
                    return Err(DomainError::IllegalState(
                        "that pending charge is being spread over months; delete it from the \
                         ledger instead of settling it here"
                            .to_owned(),
                    ));
                }
                Ok(PendingSettlement::DeletePending(Box::new(target)))
            }
            TransactionStatus::Expected => {
                if target.matched_transaction_id.is_some() {
                    return Err(DomainError::IllegalState(
                        "that expected placeholder is already matched to another charge".to_owned(),
                    ));
                }
                if self
                    .transactions
                    .find_expected_matched_to(closed.id)
                    .await?
                    .is_some()
                {
                    return Err(DomainError::IllegalState(
                        "this transaction already settles another expected placeholder".to_owned(),
                    ));
                }
                let mut placeholder = target.clone();
                placeholder.matched_transaction_id = Some(closed.id);
                placeholder.updated_at = now;
                Ok(PendingSettlement::LinkExpected {
                    before: Box::new(target),
                    after: Box::new(placeholder),
                })
            }
            TransactionStatus::Settled => Err(DomainError::IllegalState(
                "only a pending charge or an expected placeholder can be settled".to_owned(),
            )),
        }
    }

    /// Atomically triage one pending transaction (`SPEC §7` / `§4.11`): apply exactly
    /// one [`Treatment`] (plus the optional comment), all in ONE unit of work
    /// (`SERVICE-TX-1`).
    ///
    /// What removes the row from the inbox depends on the treatment:
    ///   - the three EXPENSE treatments ([`Treatment::PayDirectly`],
    ///     [`Treatment::PayFromSavings`], [`Treatment::SpreadOverMonths`]) assign the
    ///     required `category_id`; after this returns `Ok` the row has a category and
    ///     the next [`Self::pending_inbox`] read no longer returns it. Each path
    ///     counts the money EXACTLY ONCE (`BUDGET-NO-DOUBLE-CHARGE-1` /
    ///     `BUDGET-FUND-EARMARK-1`).
    ///   - [`Treatment::Transfer`] (`SPEC §4.11` D10) sets `is_transfer = true` and
    ///     assigns NO category; the inbox predicate (`status='settled' AND category_id
    ///     IS NULL AND is_transfer = false`) drops it via the flag. It touches NO fund
    ///     or obligation and is EXCLUDED from budget math on both legs via
    ///     [`counts_in_month_expense_remaining`] (`BUDGET-TRANSFER-EXCLUDE-1`). It is
    ///     never auto-applied — the caller is acting on the user's confirmation of the
    ///     [`PendingTransaction::suggested_transfer`] suggestion.
    ///
    /// # Errors
    /// [`DomainError::IllegalState`] if the transaction is not a settled inbox row
    /// (already categorized, already a transfer, or not settled — guarding against a
    /// double-triage or triaging a Plaid `pending` charge);
    /// [`DomainError::Invariant`] if the transaction is absent or an expense treatment
    /// is missing its required `category_id`; the treatment's own errors
    /// (missing/wrong-kind fund, non-positive month count); or any persistence
    /// failure.
    ///
    /// [`counts_in_month_expense_remaining`]: budget_domain::predicates::counts_in_month_expense_remaining
    // Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
    #[allow(clippy::too_many_lines)]
    pub async fn triage(
        &self,
        input: TriageInput,
        now: DateTime<Utc>,
    ) -> Result<TriageOutcome, DomainError> {
        // Load + validate the row is a real inbox row BEFORE any write: it must be
        // settled, uncategorized, and not already a transfer. This rejects
        // double-triage (already has a category OR already a transfer) and triaging a
        // Plaid `pending` charge (SPEC §4.4).
        let mut txn = self
            .transactions
            .find_by_id(input.transaction_id)
            .await?
            .ok_or_else(|| {
                DomainError::Invariant(format!("transaction {} not found", input.transaction_id))
            })?;
        if !matches!(
            txn.status,
            budget_domain::enums::TransactionStatus::Settled
                | budget_domain::enums::TransactionStatus::Pending
        ) {
            return Err(DomainError::IllegalState(
                "only a settled or pending transaction can be triaged (manual expected placeholders are managed on the ledger)"
                    .to_owned(),
            ));
        }
        if txn.category_id.is_some() {
            return Err(DomainError::IllegalState(
                "transaction is already categorized and has left the triage inbox".to_owned(),
            ));
        }
        // BUDGET-TRANSFER-EXCLUDE-1: a row already flagged as a transfer has left the
        // inbox via is_transfer=true; re-triaging it is rejected like a re-triage of a
        // categorized row (symmetry with the category guard above).
        if txn.is_transfer {
            return Err(DomainError::IllegalState(
                "transaction is already a transfer and has left the triage inbox".to_owned(),
            ));
        }
        // BUDGET-POINTS-INCOME-1: symmetric with the transfer guard — a row already
        // marked income (income_kind set) has left the inbox via income_kind IS NOT
        // NULL; re-triaging it is rejected like a re-triage of a categorized/transfer row.
        if txn.is_income() {
            return Err(DomainError::IllegalState(
                "transaction is already income and has left the triage inbox".to_owned(),
            ));
        }

        // The row as stored, for the carryover correction (BUDGET-ROLLOVER-INTEGRITY-1).
        let before = txn.clone();

        // BUDGET-NO-DOUBLE-CHARGE-1: validate the optional open charge this closed row
        // settles BEFORE any write; it is persisted in the same unit of work below.
        let settlement = match input.settles_pending_id {
            Some(pending_id) => Some(
                self.resolve_pending_settlement(&txn, pending_id, now)
                    .await?,
            ),
            None => None,
        };

        // Non-expense paths (Transfer, CountAsIncome, BudgetedIncome) assign no
        // category and touch no fund/obligation — dispatch before category resolution.
        match input.treatment {
            Treatment::Transfer => {
                return self
                    .triage_transfer(&before, txn, input.comment, settlement, now)
                    .await;
            }
            Treatment::CountAsIncome => {
                return self
                    .triage_income(
                        &before,
                        txn,
                        input.comment,
                        budget_domain::enums::IncomeKind::New,
                        settlement,
                        now,
                    )
                    .await;
            }
            Treatment::BudgetedIncome => {
                return self
                    .triage_income(
                        &before,
                        txn,
                        input.comment,
                        budget_domain::enums::IncomeKind::Budgeted,
                        settlement,
                        now,
                    )
                    .await;
            }
            Treatment::PayDirectly
            | Treatment::PayFromSavings { .. }
            | Treatment::SpreadOverMonths { .. } => {}
        }

        // Expense treatments require a category — categorizing is what removes the row
        // from the inbox for these three paths.
        let category_id = input.category_id.ok_or_else(|| {
            DomainError::Invariant(
                "a category is required for every triage treatment except Transfer and income"
                    .to_owned(),
            )
        })?;

        // Apply the category + comment edit (common to the three expense treatments).
        txn.category_id = Some(category_id);
        txn.comment = input.comment.clone();
        txn.updated_at = now;
        let txn_id = txn.id;

        // Resolve the treatment's money math OUTSIDE the unit of work (the
        // DomainError-fallible fund loads + validation live in FundService, which is
        // the single home of the money logic — no duplication here). What survives
        // into the closure is a flat set of entities to persist, so the closure only
        // does repo `.save()` calls (one transaction, SERVICE-TX-1).
        let plan = match input.treatment {
            Treatment::Transfer => {
                // Unreachable: handled above on its own path before category resolution.
                // Kept as an explicit arm so the match stays exhaustive without a
                // catch-all that could silently swallow a future treatment.
                unreachable!("Transfer is handled before category resolution")
            }
            Treatment::CountAsIncome | Treatment::BudgetedIncome => {
                // Unreachable: handled above on its own path before category resolution
                // (same reasoning as Transfer). Explicit arm keeps the match exhaustive.
                unreachable!("income treatments are handled before category resolution")
            }
            Treatment::PayDirectly => {
                // The default: the row's own amount is the in-month expense.
                // is_fund_draw stays false so it COUNTS once it has a category.
                TriagePlan {
                    fund: None,
                    obligation: None,
                }
            }
            Treatment::PayFromSavings { fund_id } => {
                // (a) fund draw — FundService applies the same draw math as a surplus
                // draw / sinking payout (mutates txn -> is_fund_draw=true, returns the
                // balance-decremented fund).
                let fund = self
                    .funds
                    .prepare_existing_fund_draw(fund_id, &mut txn, now)
                    .await?;
                TriagePlan {
                    fund: Some(fund),
                    obligation: None,
                }
            }
            Treatment::SpreadOverMonths { fund_id, months } => {
                // (b) buffer-financed — FundService applies the same
                // obligation/installment math as a buffer-financed large purchase
                // (draws the buffer, builds the obligation; txn stays the tracking
                // row).
                let (fund, obligation) = self
                    .funds
                    .prepare_existing_buffer_finance(fund_id, &mut txn, months, now)
                    .await?;
                TriagePlan {
                    fund: Some(fund),
                    obligation: Some(obligation),
                }
            }
        };

        let obligation_id = plan.obligation.as_ref().map(|o| o.id);
        let correction = self
            .carryover_correction(
                &before,
                &txn,
                plan.obligation.is_some(),
                settlement.as_ref(),
                now,
            )
            .await?;

        let transactions = Arc::clone(&self.transactions);
        let funds_repo = self.funds.fund_repo();
        // ONE unit of work: the category/comment edit and the treatment's writes
        // commit together or not at all (SERVICE-TX-1). The transaction is saved
        // FIRST so an obligation's transaction_id FK is satisfiable.
        self.uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    transactions.save(&txn, Some(uow)).await?;
                    if let Some(fund) = plan.fund {
                        funds_repo.save(&fund, Some(uow)).await?;
                    }
                    if let Some(obligation) = plan.obligation {
                        funds_repo.save_obligation(&obligation, Some(uow)).await?;
                    }
                    if let Some(settlement) = &settlement {
                        settlement.apply(transactions.as_ref(), uow).await?;
                    }
                    if let Some(correction) = &correction {
                        transactions.save(correction, Some(uow)).await?;
                    }
                    Ok::<(), budget_domain::RepositoryError>(())
                })
            })
            .await?;

        Ok(TriageOutcome {
            transaction_id: txn_id,
            obligation_id,
        })
    }

    /// Apply the [`Treatment::Transfer`] path (`SPEC §4.11` D10,
    /// `BUDGET-TRANSFER-EXCLUDE-1`): flag the row `is_transfer = true`, assign NO
    /// category, touch NO fund or obligation, and persist in ONE unit of work
    /// (`SERVICE-TX-1`).
    ///
    /// The caller has already loaded + validated `txn` is a settled, uncategorized,
    /// not-already-transfer inbox row. After this commits, the row satisfies
    /// `is_transfer = true`, so the pending-inbox predicate (`status='settled' AND
    /// category_id IS NULL AND is_transfer = false`) no longer returns it — the row
    /// leaves the inbox via the flag, not a category. The row is then EXCLUDED from
    /// budget math on both legs by [`counts_in_month_expense_remaining`] and its SQL
    /// mirrors.
    ///
    /// [`counts_in_month_expense_remaining`]: budget_domain::predicates::counts_in_month_expense_remaining
    async fn triage_transfer(
        &self,
        before: &Transaction,
        mut txn: Transaction,
        comment: Option<String>,
        settlement: Option<PendingSettlement>,
        now: DateTime<Utc>,
    ) -> Result<TriageOutcome, DomainError> {
        // The ONLY mutations: set the transfer flag and the optional comment.
        // category_id stays None (a transfer needs no category); is_fund_draw stays
        // whatever it was (default false) — a transfer is NOT a fund draw, and we do
        // not touch funds/obligations.
        txn.is_transfer = true;
        txn.comment = comment;
        txn.updated_at = now;
        let txn_id = txn.id;
        let correction = self
            .carryover_correction(before, &txn, false, settlement.as_ref(), now)
            .await?;

        let transactions = Arc::clone(&self.transactions);
        // ONE unit of work: the transaction save plus any pending settlement
        // (SERVICE-TX-1). No fund or obligation write — a transfer is not financing.
        self.uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    transactions.save(&txn, Some(uow)).await?;
                    if let Some(settlement) = &settlement {
                        settlement.apply(transactions.as_ref(), uow).await?;
                    }
                    if let Some(correction) = &correction {
                        transactions.save(correction, Some(uow)).await?;
                    }
                    Ok::<(), budget_domain::RepositoryError>(())
                })
            })
            .await?;

        Ok(TriageOutcome {
            transaction_id: txn_id,
            // A transfer creates no repayment obligation.
            obligation_id: None,
        })
    }

    /// Apply the [`Treatment::CountAsIncome`] path (`SPEC §4.12`,
    /// `BUDGET-POINTS-INCOME-1`): mark the row an income flow (`income_kind = New`),
    /// assign NO category, touch NO fund or obligation, and persist in ONE unit of
    /// work (`SERVICE-TX-1`).
    ///
    /// The caller has already loaded + validated `txn` is a settled, uncategorized,
    /// not-already-transfer, not-already-income inbox row. This adds one more guard:
    /// the amount MUST be a positive inflow — a points/cashback redemption or other
    /// income is money coming IN, so marking an outflow (`amount <= 0`) as income is a
    /// user error and is rejected rather than silently corrupting `actual_income`.
    ///
    /// After this commits the row satisfies `income_kind IS NOT NULL`, so the
    /// pending-inbox predicate (`status='settled' AND category_id IS NULL AND
    /// is_transfer=false AND income_kind IS NULL`) no longer returns it — the row
    /// leaves the inbox via the income flag, not a category. It is then EXCLUDED from
    /// the expense-remaining sum and INCLUDED in `actual_income`, netting into the
    /// rolling Other by the `D5` formula, counted once.
    ///
    /// # Errors
    /// [`DomainError::Invariant`] if the amount is not a positive inflow; or any
    /// persistence failure.
    async fn triage_income(
        &self,
        before: &Transaction,
        mut txn: Transaction,
        comment: Option<String>,
        income_kind: budget_domain::enums::IncomeKind,
        settlement: Option<PendingSettlement>,
        now: DateTime<Utc>,
    ) -> Result<TriageOutcome, DomainError> {
        // Income is money coming IN. Reject a non-positive amount so an outflow can
        // never be mislabeled income (which would wrongly inflate actual_income and the
        // rolling Other).
        if txn.amount <= budget_domain::money::Money::ZERO {
            return Err(DomainError::Invariant(format!(
                "income triage requires a positive (inflow) amount, got {}",
                txn.amount
            )));
        }
        // The ONLY mutations: mark the requested income kind (New vs Budgeted)
        // and set the optional comment. category_id stays None; is_fund_draw /
        // is_transfer stay false.
        txn.income_kind = Some(income_kind);
        txn.comment = comment;
        txn.updated_at = now;
        let txn_id = txn.id;
        let correction = self
            .carryover_correction(before, &txn, false, settlement.as_ref(), now)
            .await?;

        let transactions = Arc::clone(&self.transactions);
        // ONE unit of work: the transaction save plus any pending settlement
        // (SERVICE-TX-1). No fund or obligation write — income is not financing.
        self.uow
            .run(move |uow: &dyn UnitOfWork| {
                Box::pin(async move {
                    transactions.save(&txn, Some(uow)).await?;
                    if let Some(settlement) = &settlement {
                        settlement.apply(transactions.as_ref(), uow).await?;
                    }
                    if let Some(correction) = &correction {
                        transactions.save(correction, Some(uow)).await?;
                    }
                    Ok::<(), budget_domain::RepositoryError>(())
                })
            })
            .await?;

        Ok(TriageOutcome {
            transaction_id: txn_id,
            // Income creates no repayment obligation.
            obligation_id: None,
        })
    }
}

/// The flat set of entities one triage commits, resolved before the unit of work
/// so the closure does only repo writes (`SERVICE-TX-1`).
struct TriagePlan {
    /// The balance-changed fund (treatments a/b); `None` for pay-directly.
    fund: Option<budget_domain::fund::Fund>,
    /// The created repayment obligation (treatment b); `None` otherwise.
    obligation: Option<budget_domain::repayment_obligation::RepaymentObligation>,
}

#[cfg(test)]
mod tests;
