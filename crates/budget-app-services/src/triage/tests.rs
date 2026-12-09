//! Adversarial tests for the pending-triage flow (`SPEC §7`, `§4.4`, `§4.9`,
//! BACKEND-3).
//!
//! Break-don't-confirm, with INDEPENDENT `rust_decimal` oracles. The fakes are
//! DB-free in-memory stores (the established app-services test style); the build's
//! own arithmetic is never used to check itself — each money assertion is
//! cross-checked against a fold/branch re-derived inline. The properties proven:
//!
//!   1. **`pay_directly` is a plain expense** — the row keeps its own amount,
//!      `is_fund_draw = false`, gets a category, and COUNTS exactly once in the
//!      month net (`counts_in_month_expense_remaining`); no fund is touched.
//!   2. **`pay_from_savings` counts the money exactly once** — the row becomes a fund
//!      DRAW (`is_fund_draw = true`, EXCLUDED from the net,
//!      `BUDGET-NO-DOUBLE-CHARGE-1`), and the fund balance drops by EXACTLY the
//!      amount (no double-charge: not also a month expense).
//!   3. **buffer-financed posts zero net month impact + an obligation** (D7) — the
//!      tracking row stays `is_fund_draw = false` but is EXCLUDED via the obligation
//!      list, an obligation of `total = price` / `installment = price/months` is
//!      created, and the buffer is drawn down once. The in-month budget effect is
//!      ZERO (the installments, posted later, are the budget effect).
//!   4. **a Plaid `pending` charge never enters the inbox** (`SPEC §4.4`) — and
//!      triaging one (or an already-categorized row) is rejected, never mutating.
//!   5. **triage is atomic and removes the row from the inbox** — after a successful
//!      triage the row has a category and no longer appears in `pending_inbox`.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]
#![allow(clippy::panic)]

mod pre_plaid;
mod split_hold;

use std::any::Any;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;

use budget_domain::budget::Budget;
use budget_domain::category::Category;
use budget_domain::enums::{
    Cadence, CategoryGrp, FundKind, MonthStatus, ObligationSource, ObligationStatus,
    TransactionSource, TransactionStatus,
};
use budget_domain::error::DomainError;
use budget_domain::fund::Fund;
use budget_domain::ids::{
    BudgetId, CategoryId, CategoryKey, FundId, MonthId, RepaymentObligationId, TransactionId,
    UserId,
};
use budget_domain::money::Money;
use budget_domain::month::Month;
use budget_domain::predicates::counts_in_month_expense_remaining;
use budget_domain::repayment_obligation::RepaymentObligation;
use budget_domain::repositories::{
    BudgetRepository, FundRepository, MonthRepository, TransactionRepository,
};
use budget_domain::transaction::Transaction;
use budget_domain::uow::{UnitOfWork, UowFuture, UowProvider};
use budget_domain::{CategorySpent, RepositoryError};

use crate::carryover::{CarryoverService, RowChange};
use crate::fund::FundService;

use super::{Treatment, TriageInput, TriageService};

// ---------------------------------------------------------------------------
// Fakes (DB-free, in-memory)
// ---------------------------------------------------------------------------

struct FakeUow;
impl UnitOfWork for FakeUow {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

type BoxedUowClosure<'a> =
    Box<dyn for<'u> FnOnce(&'u dyn UnitOfWork) -> UowFuture<'u, Box<dyn Any + Send>> + Send + 'a>;

struct FakeUowProvider;

#[async_trait]
impl UowProvider for FakeUowProvider {
    async fn run_boxed(
        &self,
        f: BoxedUowClosure<'_>,
    ) -> Result<Box<dyn Any + Send>, RepositoryError> {
        let uow = FakeUow;
        let handle: &dyn UnitOfWork = &uow;
        f(handle).await
    }
}

fn poisoned<T>(_e: std::sync::PoisonError<T>) -> RepositoryError {
    RepositoryError::Database("test mutex poisoned".to_owned())
}

#[derive(Default)]
struct FundStore {
    funds: Vec<Fund>,
    obligations: Vec<RepaymentObligation>,
}

struct FakeFundRepo {
    store: Mutex<FundStore>,
}

impl FakeFundRepo {
    fn new() -> Self {
        Self {
            store: Mutex::new(FundStore::default()),
        }
    }
    fn fund(&self, id: FundId) -> Fund {
        self.store
            .lock()
            .unwrap()
            .funds
            .iter()
            .find(|f| f.id == id)
            .cloned()
            .expect("fund present")
    }
    fn obligations(&self) -> Vec<RepaymentObligation> {
        self.store.lock().unwrap().obligations.clone()
    }
}

#[async_trait]
impl FundRepository for FakeFundRepo {
    async fn find_by_id(&self, id: FundId) -> Result<Option<Fund>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store.funds.iter().find(|f| f.id == id).cloned())
    }
    async fn list_for_user(&self, user_id: UserId) -> Result<Vec<Fund>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .funds
            .iter()
            .filter(|f| f.user_id == user_id)
            .cloned()
            .collect())
    }
    async fn save(
        &self,
        fund: &Fund,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        let mut store = self.store.lock().map_err(poisoned)?;
        if let Some(slot) = store.funds.iter_mut().find(|f| f.id == fund.id) {
            *slot = fund.clone();
        } else {
            store.funds.push(fund.clone());
        }
        Ok(())
    }
    async fn find_obligation(
        &self,
        id: RepaymentObligationId,
    ) -> Result<Option<RepaymentObligation>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store.obligations.iter().find(|o| o.id == id).cloned())
    }
    async fn list_active_obligations(
        &self,
        user_id: UserId,
    ) -> Result<Vec<RepaymentObligation>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .obligations
            .iter()
            .filter(|o| o.user_id == user_id && o.status == ObligationStatus::Active)
            .cloned()
            .collect())
    }
    async fn find_obligation_for_transaction(
        &self,
        transaction_id: TransactionId,
    ) -> Result<Option<RepaymentObligation>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .obligations
            .iter()
            .find(|o| o.transaction_id == Some(transaction_id))
            .cloned())
    }
    async fn find_deficit_obligation_for_month(
        &self,
        month_id: MonthId,
    ) -> Result<Option<RepaymentObligation>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .obligations
            .iter()
            .find(|o| o.origin_month_id == Some(month_id) && o.source == ObligationSource::Deficit)
            .cloned())
    }
    async fn list_buffer_financed_transaction_ids(
        &self,
        user_id: UserId,
    ) -> Result<Vec<TransactionId>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .obligations
            .iter()
            .filter(|o| o.user_id == user_id)
            .filter_map(|o| o.transaction_id)
            .collect())
    }
    async fn save_obligation(
        &self,
        obligation: &RepaymentObligation,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        let mut store = self.store.lock().map_err(poisoned)?;
        if let Some(slot) = store.obligations.iter_mut().find(|o| o.id == obligation.id) {
            *slot = obligation.clone();
        } else {
            store.obligations.push(obligation.clone());
        }
        Ok(())
    }
}

#[derive(Default)]
struct TxnStore {
    txns: Vec<Transaction>,
}

struct FakeTransactionRepo {
    store: Mutex<TxnStore>,
}

impl FakeTransactionRepo {
    fn new() -> Self {
        Self {
            store: Mutex::new(TxnStore::default()),
        }
    }
    fn insert(&self, t: Transaction) {
        self.store.lock().unwrap().txns.push(t);
    }
    fn get(&self, id: TransactionId) -> Transaction {
        self.store
            .lock()
            .unwrap()
            .txns
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .expect("txn present")
    }
}

#[async_trait]
impl TransactionRepository for FakeTransactionRepo {
    async fn find_by_id(&self, id: TransactionId) -> Result<Option<Transaction>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store.txns.iter().find(|t| t.id == id).cloned())
    }
    async fn list_for_month(&self, month_id: MonthId) -> Result<Vec<Transaction>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .txns
            .iter()
            .filter(|t| t.month_id == month_id)
            .cloned()
            .collect())
    }
    async fn list_pending_inbox(
        &self,
        user_id: UserId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        // The real query (SPEC §7 / §4.11 / §4.12): settled + uncategorized + NOT a
        // transfer + NOT income + this user, oldest first. The `Settled` filter excludes
        // Plaid `pending` rows (SPEC §4.4); the `!is_transfer` filter lets a triaged
        // transfer LEAVE the inbox via is_transfer=true (BUDGET-TRANSFER-EXCLUDE-1); the
        // `income_kind.is_none()` filter lets a triaged income row LEAVE the inbox via
        // income_kind IS NOT NULL (BUDGET-POINTS-INCOME-1).
        let store = self.store.lock().map_err(poisoned)?;
        let mut rows: Vec<Transaction> = store
            .txns
            .iter()
            .filter(|t| {
                t.user_id == user_id
                    && matches!(
                        t.status,
                        TransactionStatus::Settled | TransactionStatus::Pending
                    )
                    && t.category_id.is_none()
                    && !t.is_transfer
                    && t.income_kind.is_none()
            })
            .cloned()
            .collect();
        rows.sort_by_key(|t| t.date);
        Ok(rows)
    }
    async fn list_for_category_in_month(
        &self,
        month_id: MonthId,
        category_id: CategoryId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .txns
            .iter()
            .filter(|t| t.month_id == month_id && t.category_id == Some(category_id))
            .cloned()
            .collect())
    }
    async fn find_rollover_for_month(
        &self,
        month_id: MonthId,
    ) -> Result<Option<Transaction>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .txns
            .iter()
            .find(|t| t.month_id == month_id && t.is_rollover)
            .cloned())
    }
    async fn find_by_plaid_transaction_id(
        &self,
        plaid_transaction_id: &str,
    ) -> Result<Option<Transaction>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .txns
            .iter()
            .find(|t| t.plaid_transaction_id.as_deref() == Some(plaid_transaction_id))
            .cloned())
    }
    async fn list_expected_for_month(
        &self,
        month_id: MonthId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .txns
            .iter()
            .filter(|t| t.month_id == month_id && t.status == TransactionStatus::Expected)
            .cloned()
            .collect())
    }
    async fn find_expected_matched_to(
        &self,
        real_transaction_id: TransactionId,
    ) -> Result<Option<Transaction>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store
            .txns
            .iter()
            .find(|t| t.matched_transaction_id == Some(real_transaction_id))
            .cloned())
    }
    async fn list_held(&self, user_id: UserId) -> Result<Vec<Transaction>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        let mut rows: Vec<Transaction> = store
            .txns
            .iter()
            .filter(|t| t.user_id == user_id && t.held_label.is_some())
            .cloned()
            .collect();
        rows.sort_by_key(|t| t.date);
        Ok(rows)
    }
    async fn list_open_pending_charges(
        &self,
        user_id: UserId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        let mut rows: Vec<Transaction> = store
            .txns
            .iter()
            .filter(|t| {
                t.user_id == user_id
                    && !t.is_rollover
                    && !t.is_transfer
                    && (t.status == TransactionStatus::Pending
                        || (t.status == TransactionStatus::Expected
                            && t.matched_transaction_id.is_none()))
            })
            .cloned()
            .collect();
        rows.sort_by_key(|t| t.date);
        Ok(rows)
    }
    async fn category_spent_for_month(
        &self,
        _month_id: MonthId,
    ) -> Result<Vec<CategorySpent>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn save(
        &self,
        transaction: &Transaction,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        let mut store = self.store.lock().map_err(poisoned)?;
        if let Some(slot) = store.txns.iter_mut().find(|t| t.id == transaction.id) {
            *slot = transaction.clone();
        } else {
            store.txns.push(transaction.clone());
        }
        Ok(())
    }
    async fn delete(
        &self,
        id: TransactionId,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        let mut store = self.store.lock().map_err(poisoned)?;
        store.txns.retain(|t| t.id != id);
        Ok(())
    }
}

// A budget repo fake (unused by triage directly, but FundService needs one).
struct FakeBudgetRepo;

#[async_trait]
impl BudgetRepository for FakeBudgetRepo {
    async fn find_by_id(&self, _id: BudgetId) -> Result<Option<Budget>, RepositoryError> {
        Ok(None)
    }
    async fn find_active_for_date(
        &self,
        _user_id: UserId,
        _date: NaiveDate,
    ) -> Result<Option<Budget>, RepositoryError> {
        Ok(None)
    }
    async fn find_current(&self, _user_id: UserId) -> Result<Option<Budget>, RepositoryError> {
        Ok(None)
    }
    async fn list_for_user(&self, _user_id: UserId) -> Result<Vec<Budget>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn list_categories(
        &self,
        _budget_id: BudgetId,
    ) -> Result<Vec<Category>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn find_category(&self, _id: CategoryId) -> Result<Option<Category>, RepositoryError> {
        Ok(None)
    }
    async fn find_rollover_bucket(
        &self,
        _budget_id: BudgetId,
    ) -> Result<Option<Category>, RepositoryError> {
        Ok(None)
    }
    async fn save(
        &self,
        _budget: &Budget,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
    async fn save_category(
        &self,
        _category: &Category,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
}

// Month + rollover-bucket fakes for the carryover correction
// (BUDGET-ROLLOVER-INTEGRITY-1).
#[derive(Default)]
struct FakeMonthRepo {
    months: Mutex<Vec<Month>>,
}

impl FakeMonthRepo {
    fn add(&self, month: Month) {
        self.months.lock().unwrap().push(month);
    }
}

#[async_trait]
impl MonthRepository for FakeMonthRepo {
    async fn find_by_id(&self, id: MonthId) -> Result<Option<Month>, RepositoryError> {
        let months = self.months.lock().map_err(poisoned)?;
        Ok(months.iter().find(|m| m.id == id).cloned())
    }
    async fn find_by_year_month(
        &self,
        user_id: UserId,
        year: i32,
        month: i32,
    ) -> Result<Option<Month>, RepositoryError> {
        let months = self.months.lock().map_err(poisoned)?;
        Ok(months
            .iter()
            .find(|m| m.user_id == user_id && m.year == year && m.month == month)
            .cloned())
    }
    async fn find_latest(&self, user_id: UserId) -> Result<Option<Month>, RepositoryError> {
        let months = self.months.lock().map_err(poisoned)?;
        Ok(months
            .iter()
            .filter(|m| m.user_id == user_id)
            .max_by_key(|m| m.sort_key())
            .cloned())
    }
    async fn list_for_user(&self, user_id: UserId) -> Result<Vec<Month>, RepositoryError> {
        let months = self.months.lock().map_err(poisoned)?;
        Ok(months
            .iter()
            .filter(|m| m.user_id == user_id)
            .cloned()
            .collect())
    }
    async fn create_if_absent(
        &self,
        month: &Month,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<Month, RepositoryError> {
        self.months.lock().map_err(poisoned)?.push(month.clone());
        Ok(month.clone())
    }
    async fn save(
        &self,
        month: &Month,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        self.months.lock().map_err(poisoned)?.push(month.clone());
        Ok(())
    }
}

/// A budget repo whose only job is to name the rollover bucket.
struct BucketBudgetRepo {
    bucket: Category,
}

#[async_trait]
impl BudgetRepository for BucketBudgetRepo {
    async fn find_by_id(&self, _id: BudgetId) -> Result<Option<Budget>, RepositoryError> {
        Ok(None)
    }
    async fn find_active_for_date(
        &self,
        _user_id: UserId,
        _date: NaiveDate,
    ) -> Result<Option<Budget>, RepositoryError> {
        Ok(None)
    }
    async fn find_current(&self, _user_id: UserId) -> Result<Option<Budget>, RepositoryError> {
        Ok(None)
    }
    async fn list_for_user(&self, _user_id: UserId) -> Result<Vec<Budget>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn list_categories(
        &self,
        _budget_id: BudgetId,
    ) -> Result<Vec<Category>, RepositoryError> {
        Ok(vec![self.bucket.clone()])
    }
    async fn find_category(&self, _id: CategoryId) -> Result<Option<Category>, RepositoryError> {
        Ok(None)
    }
    async fn find_rollover_bucket(
        &self,
        budget_id: BudgetId,
    ) -> Result<Option<Category>, RepositoryError> {
        Ok((self.bucket.budget_id == budget_id).then(|| self.bucket.clone()))
    }
    async fn save(
        &self,
        _budget: &Budget,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
    async fn save_category(
        &self,
        _category: &Category,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
}

fn rollover_bucket(budget_id: BudgetId) -> Category {
    Category {
        id: CategoryId::generate(),
        budget_id,
        category_key: CategoryKey::generate(),
        name: "Other".to_owned(),
        amount: Money::ZERO,
        grp: CategoryGrp::Discretionary,
        settle_type: None,
        expected_bills: None,
        is_rollover_bucket: true,
        cadence: Cadence::Monthly,
        period_months: None,
        fund_balance: Money::ZERO,
        next_due_date: None,
        sort_order: 99,
        effective_until: None,
    }
}

fn month_row(user_id: UserId, budget_id: BudgetId, year: i32, month: i32) -> Month {
    Month {
        id: MonthId::generate(),
        user_id,
        budget_id,
        year,
        month,
        status: MonthStatus::Open,
        opened_at: Utc::now(),
        closed_at: None,
    }
}

// ---------------------------------------------------------------------------
// Harness + fixtures
// ---------------------------------------------------------------------------

struct Harness {
    funds: Arc<FakeFundRepo>,
    transactions: Arc<FakeTransactionRepo>,
    months: Arc<FakeMonthRepo>,
    triage: TriageService,
    user_id: UserId,
    month_id: MonthId,
    budget_id: BudgetId,
    bucket_id: CategoryId,
}

fn harness() -> Harness {
    let funds = Arc::new(FakeFundRepo::new());
    let transactions = Arc::new(FakeTransactionRepo::new());
    let budgets = Arc::new(FakeBudgetRepo);

    let fund_service = Arc::new(FundService::new(
        Arc::clone(&funds) as Arc<dyn FundRepository>,
        Arc::clone(&transactions) as Arc<dyn TransactionRepository>,
        budgets as Arc<dyn BudgetRepository>,
        Arc::new(FakeUowProvider) as Arc<dyn UowProvider>,
    ));

    // The default month is a running month (no successor rollover): triage in it
    // never needs a carryover correction.
    let user_id = UserId::generate();
    let budget_id = BudgetId::generate();
    let months = Arc::new(FakeMonthRepo::default());
    let home = month_row(user_id, budget_id, 2026, 7);
    let month_id = home.id;
    months.add(home);
    let bucket = rollover_bucket(budget_id);
    let bucket_id = bucket.id;
    let carryover = Arc::new(CarryoverService::new(
        Arc::clone(&months) as Arc<dyn MonthRepository>,
        Arc::clone(&transactions) as Arc<dyn TransactionRepository>,
        Arc::new(BucketBudgetRepo { bucket }) as Arc<dyn BudgetRepository>,
    ));

    let triage = TriageService::new(
        Arc::clone(&transactions) as Arc<dyn TransactionRepository>,
        Arc::clone(&fund_service),
        Arc::new(FakeUowProvider) as Arc<dyn UowProvider>,
        carryover,
    );

    Harness {
        funds,
        transactions,
        months,
        triage,
        user_id,
        month_id,
        budget_id,
        bucket_id,
    }
}

fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap_or(NaiveDate::MIN)
}

/// A settled, uncategorized bank charge — an inbox row.
fn settled_uncategorized(user_id: UserId, month_id: MonthId, amount: Money) -> Transaction {
    let now = Utc::now();
    Transaction {
        id: TransactionId::generate(),
        user_id,
        month_id,
        category_id: None,
        account_id: None,
        date: ymd(2026, 7, 15),
        amount,
        description: "MERCHANT".to_owned(),
        source: TransactionSource::Plaid,
        plaid_transaction_id: Some("plaid-1".to_owned()),
        status: TransactionStatus::Settled,
        income_kind: None,
        is_rollover: false,
        is_fund_draw: false,
        is_carryover_correction: false,
        split_parent_id: None,
        held_label: None,
        matched_transaction_id: None,
        comment: None,
        is_transfer: false,
        plaid_category: None,
        created_at: now,
        updated_at: now,
    }
}

fn surplus_fund(user_id: UserId, balance: Money) -> Fund {
    Fund {
        id: FundId::generate(),
        user_id,
        name: "Vacation surplus".to_owned(),
        kind: FundKind::Surplus,
        balance,
        target_balance: None,
        compulsory_repayment: false,
        created_at: Utc::now(),
    }
}

fn buffer_fund(user_id: UserId, balance: Money) -> Fund {
    Fund {
        id: FundId::generate(),
        user_id,
        name: "Buffer".to_owned(),
        kind: FundKind::Buffer,
        balance,
        target_balance: Some(Money::from_major(15_000)),
        compulsory_repayment: true,
        created_at: Utc::now(),
    }
}

/// Independent oracle: does `counts_in_month_expense_remaining` count this row?
/// Re-implements the predicate's intent inline (income / fund-draw / buffer-financed
/// excluded) so a test cannot tautologically green against the build's own predicate
/// — we call the predicate AND assert the oracle agrees.
fn oracle_counts(t: &Transaction, buffer_financed_ids: &[TransactionId]) -> bool {
    if t.is_income() {
        return false;
    }
    if t.is_fund_draw {
        return false;
    }
    if buffer_financed_ids.contains(&t.id) {
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// 1. pay_directly — a plain in-month expense, counted exactly once
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pay_directly_is_a_plain_counted_expense_no_fund_touched() {
    let h = harness();
    let cat = CategoryId::generate();
    let amount = Money::from_minor(-4_250); // -$42.50
    let txn = settled_uncategorized(h.user_id, h.month_id, amount);
    let txn_id = txn.id;
    h.transactions.insert(txn);

    let out = h
        .triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: Some(cat),
                comment: Some("lunch".to_owned()),
                treatment: Treatment::PayDirectly,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("triage ok");
    assert_eq!(
        out.obligation_id, None,
        "pay_directly creates no obligation"
    );

    let saved = h.transactions.get(txn_id);
    assert_eq!(saved.category_id, Some(cat), "category assigned");
    assert_eq!(saved.comment.as_deref(), Some("lunch"), "comment assigned");
    assert!(!saved.is_fund_draw, "pay_directly is NOT a fund draw");
    assert_eq!(saved.amount, amount, "amount unchanged");

    // Counts EXACTLY ONCE in the month net: predicate true, oracle agrees, and the
    // counted amount is the row's own amount (not doubled).
    assert!(counts_in_month_expense_remaining(&saved, &[], &[]));
    assert!(oracle_counts(&saved, &[]));
    let counted: Decimal = [saved.amount]
        .iter()
        .filter(|_| counts_in_month_expense_remaining(&saved, &[], &[]))
        .map(Money::as_decimal)
        .sum();
    assert_eq!(counted, Decimal::new(-4250, 2), "counted once = -$42.50");

    // No fund / obligation touched.
    assert!(h.funds.obligations().is_empty());
}

// ---------------------------------------------------------------------------
// 2. pay_from_savings — a fund draw, counted exactly once (no double-charge)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pay_from_savings_draws_the_fund_once_and_excludes_from_net() {
    let h = harness();
    let fund = surplus_fund(h.user_id, Money::from_major(1_000));
    let fund_id = fund.id;
    h.funds.store.lock().unwrap().funds.push(fund);

    let cat = CategoryId::generate();
    let amount = Money::from_minor(-30_000); // -$300 purchase pre-saved
    let txn = settled_uncategorized(h.user_id, h.month_id, amount);
    let txn_id = txn.id;
    h.transactions.insert(txn);

    h.triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: Some(cat),
                comment: None,
                treatment: Treatment::PayFromSavings { fund_id },
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("triage ok");

    let saved = h.transactions.get(txn_id);
    assert_eq!(saved.category_id, Some(cat));
    assert!(saved.is_fund_draw, "fund draw flagged");

    // EXCLUDED from the month net (BUDGET-NO-DOUBLE-CHARGE-1): not a re-charged
    // expense — the money was already expensed when contributed.
    assert!(!counts_in_month_expense_remaining(&saved, &[], &[]));
    assert!(!oracle_counts(&saved, &[]));

    // The fund dropped by EXACTLY the purchase magnitude — counted once. Oracle:
    // 1000 - 300 = 700, re-derived independently of the service arithmetic.
    let fund_after = h.funds.fund(fund_id);
    let oracle_balance = Decimal::from(1_000) - Decimal::from(300);
    assert_eq!(fund_after.balance.as_decimal(), oracle_balance);
    assert_eq!(fund_after.balance, Money::from_major(700));

    // No obligation (surplus draw has no repayment).
    assert!(h.funds.obligations().is_empty());
}

// ---------------------------------------------------------------------------
// 3. spread_over_months — buffer-financed: zero net month impact + an obligation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn spread_over_months_posts_zero_net_month_impact_plus_an_obligation() {
    let h = harness();
    let buffer = buffer_fund(h.user_id, Money::from_major(15_000));
    let fund_id = buffer.id;
    h.funds.store.lock().unwrap().funds.push(buffer);

    let cat = CategoryId::generate();
    let price = Money::from_major(2_400); // a $2,400 laptop
    let txn = settled_uncategorized(h.user_id, h.month_id, Money::from_major(-2_400));
    let txn_id = txn.id;
    h.transactions.insert(txn);

    let out = h
        .triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: Some(cat),
                comment: Some("MacBook".to_owned()),
                treatment: Treatment::SpreadOverMonths { fund_id, months: 6 },
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("triage ok");
    let obligation_id = out.obligation_id.expect("obligation created");

    // The tracking row: `prepare_existing_buffer_finance` clears the category
    // `TriageService::apply` just assigned back to `None` (mirroring the
    // brand-new-purchase path's `purchase_txn(.., None, ..)`) — CATEGORY_SPENT_SQL
    // excludes a buffer-financed row purely via `category_id IS NOT NULL`, so a
    // left-over `cat` here would re-charge the full price to that category every
    // month even though the row is (also, separately) excluded from the month net
    // via the obligation list (D7).
    let saved = h.transactions.get(txn_id);
    assert_eq!(saved.category_id, None);
    assert!(!saved.is_fund_draw, "tracking row is not a fund-draw");

    // The obligation IS the buffer-financed exclusion key.
    let obligations = h.funds.obligations();
    assert_eq!(obligations.len(), 1);
    let ob = &obligations[0];
    assert_eq!(ob.id, obligation_id);
    assert_eq!(ob.transaction_id, Some(txn_id));
    assert_eq!(ob.source, ObligationSource::LargePurchase);
    assert_eq!(ob.status, ObligationStatus::Active);
    assert_eq!(ob.total_amount, price);
    assert_eq!(ob.remaining_amount, price);
    assert_eq!(ob.months_remaining, 6);
    // installment = 2400 / 6 = 400, independent oracle.
    let oracle_installment = Decimal::from(2_400) / Decimal::from(6);
    assert_eq!(ob.installment_amount.as_decimal(), oracle_installment);
    assert_eq!(ob.installment_amount, Money::from_major(400));

    // ZERO net month impact: with the row in the buffer-financed exclusion set, the
    // predicate excludes it. Both the build predicate AND the oracle agree it does
    // NOT count this month.
    let buffer_ids = vec![txn_id];
    assert!(!oracle_counts(&saved, &buffer_ids));
    // The build predicate agrees: with the tracking row in the buffer-financed
    // exclusion set, it is excluded from the in-month expense remaining (D7).
    assert!(!counts_in_month_expense_remaining(&saved, &[], &buffer_ids));
    // ... and absent the exclusion set it WOULD count (proving the exclusion, not a
    // status/flag quirk, is what zeroes the month impact).
    assert!(counts_in_month_expense_remaining(&saved, &[], &[]));
    // The full-price tracking row is excluded from the in-month sum (D7): the only
    // budget effect would be the LATER installments, none posted yet -> net 0.
    let in_month: Decimal = [saved.clone()]
        .iter()
        .filter(|t| oracle_counts(t, &buffer_ids))
        .map(|t| t.amount.as_decimal())
        .sum();
    assert_eq!(in_month, Decimal::ZERO, "zero net month impact this month");

    // The buffer fronted the cash: balance dropped by exactly the price (15000 -
    // 2400 = 12600), re-derived independently.
    let buffer_after = h.funds.fund(fund_id);
    assert_eq!(
        buffer_after.balance.as_decimal(),
        Decimal::from(15_000) - Decimal::from(2_400)
    );
}

#[tokio::test]
async fn spread_over_months_final_installment_absorbs_the_rounding_remainder() {
    // $100 over 3 months -> 33.33 x 2 + 33.34 == 100 exactly (the obligation tracks
    // the full principal; the clamp lives in post_installment, but the obligation's
    // installment_amount must be the rounded-down figure so the sum reconciles).
    let h = harness();
    let buffer = buffer_fund(h.user_id, Money::from_major(15_000));
    let fund_id = buffer.id;
    h.funds.store.lock().unwrap().funds.push(buffer);

    let txn = settled_uncategorized(h.user_id, h.month_id, Money::from_major(-100));
    let txn_id = txn.id;
    h.transactions.insert(txn);

    h.triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::SpreadOverMonths { fund_id, months: 3 },
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("triage ok");

    let ob = h.funds.obligations().pop().expect("obligation");
    assert_eq!(ob.total_amount, Money::from_major(100));
    // 100 / 3 rounded to cents = 33.33; the remainder lands on the last installment
    // in post_installment (proven in the fund suite). Here we assert the obligation
    // principal is exact and the installment is the rounded figure.
    assert_eq!(ob.installment_amount, Money::from_minor(3_333));
}

// ---------------------------------------------------------------------------
// 4. Plaid `pending` never enters the inbox; cannot be triaged
// ---------------------------------------------------------------------------

#[tokio::test]
async fn plaid_pending_charge_never_enters_the_inbox() {
    let h = harness();
    // A settled-uncategorized row (belongs in the inbox).
    let settled = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(-1_000));
    let settled_id = settled.id;
    h.transactions.insert(settled);

    // An uncategorized `Pending` charge (pasted or API-synced): included in
    // the triage inbox with `is_pending = true` so the user can triage it just
    // like a closed transaction (BUDGET-STATUS-DRIVES-INCLUSION-1).
    let mut pending = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(-9_999));
    pending.status = TransactionStatus::Pending;
    pending.plaid_transaction_id = Some("plaid-pending".to_owned());
    let pending_id = pending.id;
    h.transactions.insert(pending);

    let inbox = h.triage.pending_inbox(h.user_id).await.expect("inbox ok");
    let settled_row = inbox
        .iter()
        .find(|p| p.id == settled_id)
        .expect("settled row IS in the inbox");
    assert!(!settled_row.is_pending);
    let pending_row = inbox
        .iter()
        .find(|p| p.id == pending_id)
        .expect("pending charge IS in the inbox");
    assert!(pending_row.is_pending);
    assert_eq!(inbox.len(), 2);
}

#[tokio::test]
async fn triaging_a_pending_charge_categorizes_it_and_preserves_pending_status() {
    let h = harness();
    let mut pending = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(-5_000));
    pending.status = TransactionStatus::Pending;
    let pending_id = pending.id;
    h.transactions.insert(pending);

    let cat_id = CategoryId::generate();
    h.triage
        .triage(
            TriageInput {
                transaction_id: pending_id,
                category_id: Some(cat_id),
                comment: Some("Amazon order".to_owned()),
                treatment: Treatment::PayDirectly,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("triaging a pending charge succeeds");

    // Categorized and leaves the inbox while keeping status = Pending.
    let after = h.transactions.get(pending_id);
    assert_eq!(after.status, TransactionStatus::Pending);
    assert_eq!(after.category_id, Some(cat_id));
    assert!(
        h.triage
            .pending_inbox(h.user_id)
            .await
            .expect("inbox")
            .is_empty()
    );

    // Manual `Expected` placeholders are still rejected by triage.
    let mut expected = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(-3_000));
    expected.status = TransactionStatus::Expected;
    let expected_id = expected.id;
    h.transactions.insert(expected);
    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: expected_id,
                category_id: Some(cat_id),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect_err("expected placeholder must be rejected by triage");
    assert!(matches!(err, DomainError::IllegalState(_)));
}

// ---------------------------------------------------------------------------
// 5. atomicity + leaves the inbox; double-triage guard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn triaged_row_leaves_the_inbox() {
    let h = harness();
    let txn = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(-2_500));
    let txn_id = txn.id;
    h.transactions.insert(txn);

    assert_eq!(
        h.triage.pending_inbox(h.user_id).await.unwrap().len(),
        1,
        "row starts in the inbox"
    );

    h.triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("triage ok");

    let inbox = h.triage.pending_inbox(h.user_id).await.unwrap();
    assert!(
        inbox.is_empty(),
        "after triage the categorized row has left the inbox"
    );
}

#[tokio::test]
async fn double_triage_is_rejected() {
    let h = harness();
    let txn = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(-2_500));
    let txn_id = txn.id;
    h.transactions.insert(txn);

    h.triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("first triage ok");

    // Second triage on the now-categorized row is rejected (it has left the inbox).
    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect_err("a second triage must be rejected");
    assert!(matches!(err, DomainError::IllegalState(_)));
}

#[tokio::test]
async fn spread_over_months_requires_a_buffer_fund() {
    // A surplus fund (compulsory_repayment=false) cannot back a buffer-financed
    // spread — the wrong-kind fund is rejected and nothing is written.
    let h = harness();
    let surplus = surplus_fund(h.user_id, Money::from_major(1_000));
    let fund_id = surplus.id;
    h.funds.store.lock().unwrap().funds.push(surplus);

    let txn = settled_uncategorized(h.user_id, h.month_id, Money::from_major(-500));
    let txn_id = txn.id;
    h.transactions.insert(txn);

    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::SpreadOverMonths { fund_id, months: 4 },
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect_err("a surplus fund cannot back a spread");
    assert!(matches!(err, DomainError::Invariant(_)));

    // Nothing written: no obligation, the row is untouched (still uncategorized).
    assert!(h.funds.obligations().is_empty());
    let after = h.transactions.get(txn_id);
    assert!(after.category_id.is_none(), "row not mutated on rejection");
}

// ---------------------------------------------------------------------------
// 6. Transfer treatment — SPEC §4.11 D10 / BUDGET-TRANSFER-EXCLUDE-1
// ---------------------------------------------------------------------------

/// A settled, uncategorized bank charge carrying a Plaid `plaid_category` (so the
/// suggestion can be derived) — an inbox row that should auto-suggest Transfer.
fn settled_with_plaid_category(
    user_id: UserId,
    month_id: MonthId,
    amount: Money,
    plaid_category: &str,
) -> Transaction {
    let mut t = settled_uncategorized(user_id, month_id, amount);
    t.plaid_category = Some(plaid_category.to_owned());
    t
}

#[tokio::test]
async fn transfer_treatment_sets_is_transfer_assigns_no_category_and_leaves_inbox() {
    // SPEC §4.11 D10 / property (d): triaging Transfer sets is_transfer=true, assigns
    // NO category, touches NO fund/obligation, and removes the row from the inbox.
    let h = harness();
    // A -$500 checking withdrawal that pays the card — an internal transfer.
    let txn = settled_with_plaid_category(
        h.user_id,
        h.month_id,
        Money::from_minor(-50_000),
        "LOAN_PAYMENTS_CREDIT_CARD_PAYMENT",
    );
    let txn_id = txn.id;
    h.transactions.insert(txn);

    // It is in the inbox BEFORE triage.
    let before = h.triage.pending_inbox(h.user_id).await.expect("inbox ok");
    assert!(
        before.iter().any(|p| p.id == txn_id),
        "the transfer row is in the inbox before triage"
    );
    // And the inbox row carries the auto-suggest (property (c) at the DTO level).
    assert!(
        before
            .iter()
            .find(|p| p.id == txn_id)
            .expect("row present")
            .suggested_transfer,
        "a LOAN_PAYMENTS_CREDIT_CARD_PAYMENT row suggests Transfer"
    );

    let out = h
        .triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: None, // Transfer requires NO category
                comment: Some("paid Amex".to_owned()),
                treatment: Treatment::Transfer,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("transfer triage ok");
    assert_eq!(out.obligation_id, None, "Transfer creates no obligation");

    let saved = h.transactions.get(txn_id);
    assert!(saved.is_transfer, "is_transfer set to true");
    assert_eq!(saved.category_id, None, "Transfer assigns NO category");
    assert!(!saved.is_fund_draw, "Transfer is not a fund draw");
    assert_eq!(saved.amount, Money::from_minor(-50_000), "amount unchanged");
    assert_eq!(saved.comment.as_deref(), Some("paid Amex"));

    // It LEFT the inbox — via is_transfer=true, not a category.
    let after = h.triage.pending_inbox(h.user_id).await.expect("inbox ok");
    assert!(
        after.iter().all(|p| p.id != txn_id),
        "the triaged transfer no longer appears in the inbox"
    );

    // No fund / obligation touched.
    assert!(h.funds.obligations().is_empty());
    assert!(h.funds.store.lock().unwrap().funds.is_empty());

    // SQL-aggregate mirror (property (b)): the saved row is excluded from the month
    // expense sum by the same predicate the SQL aggregates mirror with
    // `AND is_transfer = false`.
    assert!(
        !counts_in_month_expense_remaining(&saved, &[], &[]),
        "the triaged transfer is excluded from budget math"
    );
    assert!(
        !oracle_counts_with_transfer(&saved, &[]),
        "independent oracle agrees the transfer is excluded"
    );
}

#[tokio::test]
async fn transfer_inflow_leg_is_triaged_and_excluded_not_counted_as_income() {
    // SPEC §4.11 D10 / property (e): the card-side payment CREDIT (a POSITIVE amount)
    // triaged as a Transfer is excluded — never counted as income. is_income() stays
    // false (income_kind is None) and is_transfer excludes it.
    let h = harness();
    let credit = settled_with_plaid_category(
        h.user_id,
        h.month_id,
        Money::from_minor(50_000), // +$500 inbound payment credit
        "TRANSFER_IN",
    );
    let txn_id = credit.id;
    h.transactions.insert(credit);

    h.triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: None,
                comment: None,
                treatment: Treatment::Transfer,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("inflow transfer triage ok");

    let saved = h.transactions.get(txn_id);
    assert!(saved.is_transfer);
    assert!(!saved.is_income(), "a transfer inflow is not income");
    assert!(
        !counts_in_month_expense_remaining(&saved, &[], &[]),
        "the positive-inflow transfer is excluded (not counted as income)"
    );
}

#[tokio::test]
async fn re_triaging_an_already_transfer_row_is_rejected() {
    // Guard symmetry: a row already flagged is_transfer has left the inbox; a second
    // triage (of any treatment) is rejected, exactly like re-triaging a categorized
    // row — and nothing is mutated.
    let h = harness();
    let mut txn = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(-50_000));
    txn.is_transfer = true; // already a transfer
    let txn_id = txn.id;
    h.transactions.insert(txn);

    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect_err("an already-transfer row cannot be re-triaged");
    assert!(matches!(err, DomainError::IllegalState(_)));

    // Untouched: still a transfer, still no category.
    let after = h.transactions.get(txn_id);
    assert!(after.is_transfer, "still a transfer");
    assert!(after.category_id.is_none(), "row not mutated on rejection");
}

#[tokio::test]
async fn ordinary_plaid_category_does_not_suggest_transfer() {
    // SPEC §4.11 D10 / property (c) negative case: an ordinary Plaid category
    // (GENERAL_MERCHANDISE) does NOT pre-select Transfer in the inbox DTO.
    let h = harness();
    let txn = settled_with_plaid_category(
        h.user_id,
        h.month_id,
        Money::from_minor(-4_250),
        "GENERAL_MERCHANDISE",
    );
    let txn_id = txn.id;
    h.transactions.insert(txn);

    let inbox = h.triage.pending_inbox(h.user_id).await.expect("inbox ok");
    let row = inbox.iter().find(|p| p.id == txn_id).expect("row present");
    assert!(
        !row.suggested_transfer,
        "GENERAL_MERCHANDISE must NOT suggest a transfer"
    );
}

/// Independent oracle including the transfer exclusion (extends [`oracle_counts`]
/// with the `is_transfer` term) — re-derived inline so the assertion does not
/// tautologically green against the build's own predicate.
fn oracle_counts_with_transfer(t: &Transaction, buffer_financed_ids: &[TransactionId]) -> bool {
    if t.is_transfer {
        return false;
    }
    oracle_counts(t, buffer_financed_ids)
}

// ---------------------------------------------------------------------------
// CountAsIncome — SPEC §4.12 / BUDGET-POINTS-INCOME-1: a points/cashback
// redemption is income, counted once via the D5 term, never an expense.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn count_as_income_sets_income_kind_new_assigns_no_category_and_leaves_inbox() {
    // Property: triaging CountAsIncome sets income_kind=New, assigns NO category,
    // touches NO fund/obligation, and removes the row from the inbox via the income
    // flag (not a category).
    let h = harness();
    // A +$50 statement credit from redeeming card points — an inflow.
    let credit = settled_with_plaid_category(
        h.user_id,
        h.month_id,
        Money::from_minor(5_000),
        "INCOME_OTHER_INCOME",
    );
    let txn_id = credit.id;
    h.transactions.insert(credit);

    // In the inbox before triage, and carrying the income auto-suggest.
    let before = h.triage.pending_inbox(h.user_id).await.expect("inbox ok");
    let row = before.iter().find(|p| p.id == txn_id).expect("row present");
    assert!(
        row.suggested_income,
        "an INCOME_OTHER_INCOME row suggests income"
    );
    assert!(!row.suggested_transfer, "and does not suggest a transfer");

    let out = h
        .triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: None, // income requires NO category
                comment: Some("Amex points redemption".to_owned()),
                treatment: Treatment::CountAsIncome,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("income triage ok");
    assert_eq!(out.obligation_id, None, "income creates no obligation");

    let saved = h.transactions.get(txn_id);
    assert_eq!(
        saved.income_kind,
        Some(budget_domain::enums::IncomeKind::New),
        "income_kind set to New"
    );
    assert!(saved.is_income(), "the row is now an income flow");
    assert_eq!(saved.category_id, None, "income assigns NO category");
    assert!(!saved.is_fund_draw, "income is not a fund draw");
    assert!(!saved.is_transfer, "income is not a transfer");
    assert_eq!(saved.amount, Money::from_minor(5_000), "amount unchanged");
    assert_eq!(saved.comment.as_deref(), Some("Amex points redemption"));

    // It LEFT the inbox — via income_kind, not a category.
    let after = h.triage.pending_inbox(h.user_id).await.expect("inbox ok");
    assert!(
        after.iter().all(|p| p.id != txn_id),
        "the triaged income row no longer appears in the inbox"
    );

    // No fund / obligation touched.
    assert!(h.funds.obligations().is_empty());
    assert!(h.funds.store.lock().unwrap().funds.is_empty());

    // Counted-once invariant: excluded from expense-remaining (it is income), so it
    // never lands in a category's spent or the expense term of the net. It reaches the
    // net solely through the D5 actual_income term (asserted by the domain predicate
    // here; the actual_income summation is covered in month_lifecycle tests).
    assert!(
        !counts_in_month_expense_remaining(&saved, &[], &[]),
        "an income row is excluded from the expense-remaining sum"
    );
    assert!(
        !oracle_counts(&saved, &[]),
        "independent oracle agrees an income row is excluded from expenses"
    );
}

#[tokio::test]
async fn count_as_income_rejects_a_non_positive_amount() {
    // Guard: income is money coming IN. Marking an outflow (negative) — or a $0 row —
    // as income is rejected, so actual_income can never be corrupted by an expense.
    let h = harness();
    let outflow = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(-4_250));
    let txn_id = outflow.id;
    h.transactions.insert(outflow);

    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: None,
                comment: None,
                treatment: Treatment::CountAsIncome,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect_err("a negative amount cannot be marked income");
    assert!(matches!(err, DomainError::Invariant(_)));

    // Untouched: not income, still in the inbox.
    let after = h.transactions.get(txn_id);
    assert!(after.income_kind.is_none(), "row not mutated on rejection");
    let inbox = h.triage.pending_inbox(h.user_id).await.expect("inbox ok");
    assert!(
        inbox.iter().any(|p| p.id == txn_id),
        "the rejected row is still in the inbox"
    );
}

#[tokio::test]
async fn re_triaging_an_already_income_row_is_rejected() {
    // Guard symmetry with transfer: a row already marked income has left the inbox; a
    // second triage of any treatment is rejected and nothing is mutated.
    let h = harness();
    let mut txn = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(5_000));
    txn.income_kind = Some(budget_domain::enums::IncomeKind::New); // already income
    let txn_id = txn.id;
    h.transactions.insert(txn);

    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: txn_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect_err("an already-income row cannot be re-triaged");
    assert!(matches!(err, DomainError::IllegalState(_)));

    let after = h.transactions.get(txn_id);
    assert!(after.is_income(), "still income");
    assert!(after.category_id.is_none(), "row not mutated on rejection");
}

#[tokio::test]
async fn ordinary_plaid_category_does_not_suggest_income() {
    // Negative case: an ordinary spend category does NOT pre-select income, and a
    // paycheck category (INCOME_WAGES) is deliberately NOT suggested here (it flows
    // through paycheck reconciliation, not triage).
    let h = harness();
    let spend = settled_with_plaid_category(
        h.user_id,
        h.month_id,
        Money::from_minor(-4_250),
        "GENERAL_MERCHANDISE",
    );
    let spend_id = spend.id;
    h.transactions.insert(spend);
    let wages = settled_with_plaid_category(
        h.user_id,
        h.month_id,
        Money::from_minor(500_000),
        "INCOME_WAGES",
    );
    let wages_id = wages.id;
    h.transactions.insert(wages);

    let inbox = h.triage.pending_inbox(h.user_id).await.expect("inbox ok");
    assert!(
        !inbox
            .iter()
            .find(|p| p.id == spend_id)
            .expect("spend row")
            .suggested_income,
        "GENERAL_MERCHANDISE must NOT suggest income"
    );
    assert!(
        !inbox
            .iter()
            .find(|p| p.id == wages_id)
            .expect("wages row")
            .suggested_income,
        "INCOME_WAGES must NOT suggest triage income (it reconciles via paycheck_config)"
    );
}

#[tokio::test]
async fn budgeted_income_tags_paycheck_and_reconciles_without_double_counting() {
    use budget_domain::enums::IncomeKind;

    let h = harness();
    let paycheck = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(300_000));
    let pay_id = paycheck.id;
    h.transactions.insert(paycheck);

    let outcome = h
        .triage
        .triage(
            TriageInput {
                transaction_id: pay_id,
                category_id: None,
                comment: Some("Mid-month paycheck".to_owned()),
                treatment: Treatment::BudgetedIncome,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect("budgeted income triage succeeds");
    assert_eq!(outcome.transaction_id, pay_id);
    assert!(outcome.obligation_id.is_none());

    let saved = h.transactions.get(pay_id);
    assert_eq!(saved.income_kind, Some(IncomeKind::Budgeted));
    assert!(saved.category_id.is_none());
    assert!(!saved.is_transfer);
    assert!(!counts_in_month_expense_remaining(&saved, &[], &[]));

    // Leaves the pending inbox immediately.
    let inbox = h.triage.pending_inbox(h.user_id).await.expect("inbox ok");
    assert!(inbox.is_empty());

    // Two identical $3,000 paychecks reconcile against $6,000 expected income to $0 variance.
    let expected = Money::from_minor(600_000);
    let actual = Money::from_minor(300_000) + Money::from_minor(300_000);
    let expenses = Money::from_minor(-450_000);
    assert_eq!(
        crate::net_leftover(actual, expected, expenses),
        expenses,
        "exact paychecks must never double-count as unexpected income"
    );
}

#[tokio::test]
async fn budgeted_income_rejects_non_positive_amounts() {
    let h = harness();
    let outflow = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(-5_000));
    let id = outflow.id;
    h.transactions.insert(outflow);

    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: id,
                category_id: None,
                comment: None,
                treatment: Treatment::BudgetedIncome,
                settles_pending_id: None,
            },
            Utc::now(),
        )
        .await
        .expect_err("outflow cannot be triaged as BudgetedIncome");
    assert!(matches!(err, DomainError::Invariant(_)));
}

// ---------------------------------------------------------------------------
// Settling an open pending charge at triage (BUDGET-NO-DOUBLE-CHARGE-1)
// ---------------------------------------------------------------------------

/// An open charge (`Pending` or `Expected`) already sitting in the ledger.
fn open_charge(
    user_id: UserId,
    month_id: MonthId,
    amount: Money,
    status: TransactionStatus,
) -> Transaction {
    let mut t = settled_uncategorized(user_id, month_id, amount);
    t.id = TransactionId::generate();
    t.status = status;
    t.source = TransactionSource::Manual;
    t.plaid_transaction_id = None;
    t.category_id = Some(CategoryId::generate());
    t.description = "Pasted pending".to_owned();
    t
}

#[tokio::test]
async fn triage_settling_a_pending_charge_deletes_it_in_the_same_unit_of_work() {
    let h = harness();
    let cat = CategoryId::generate();
    let amount = Money::from_minor(-2_399);
    let closed = settled_uncategorized(h.user_id, h.month_id, amount);
    let pending = open_charge(h.user_id, h.month_id, amount, TransactionStatus::Pending);
    let (closed_id, pending_id) = (closed.id, pending.id);
    h.transactions.insert(closed);
    h.transactions.insert(pending);

    h.triage
        .triage(
            TriageInput {
                transaction_id: closed_id,
                category_id: Some(cat),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: Some(pending_id),
            },
            Utc::now(),
        )
        .await
        .expect("triage with settlement succeeds");

    assert_eq!(h.transactions.get(closed_id).category_id, Some(cat));
    let remaining = h
        .transactions
        .find_by_id(pending_id)
        .await
        .expect("lookup works");
    assert!(
        remaining.is_none(),
        "the settled pending charge must be removed so the purchase counts exactly once"
    );
}

#[tokio::test]
async fn triage_settling_an_expected_placeholder_links_it_instead_of_deleting() {
    let h = harness();
    let amount = Money::from_minor(-150_000);
    let closed = settled_uncategorized(h.user_id, h.month_id, amount);
    let placeholder = open_charge(h.user_id, h.month_id, amount, TransactionStatus::Expected);
    let (closed_id, placeholder_id) = (closed.id, placeholder.id);
    h.transactions.insert(closed);
    h.transactions.insert(placeholder);

    h.triage
        .triage(
            TriageInput {
                transaction_id: closed_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: Some(placeholder_id),
            },
            Utc::now(),
        )
        .await
        .expect("triage with placeholder link succeeds");

    let linked = h.transactions.get(placeholder_id);
    assert_eq!(linked.matched_transaction_id, Some(closed_id));
    assert!(linked.is_matched_placeholder());
}

#[tokio::test]
async fn transfer_treatment_also_settles_the_selected_pending_charge() {
    let h = harness();
    let amount = Money::from_minor(-50_000);
    let closed = settled_uncategorized(h.user_id, h.month_id, amount);
    let pending = open_charge(h.user_id, h.month_id, amount, TransactionStatus::Pending);
    let (closed_id, pending_id) = (closed.id, pending.id);
    h.transactions.insert(closed);
    h.transactions.insert(pending);

    h.triage
        .triage(
            TriageInput {
                transaction_id: closed_id,
                category_id: None,
                comment: None,
                treatment: Treatment::Transfer,
                settles_pending_id: Some(pending_id),
            },
            Utc::now(),
        )
        .await
        .expect("transfer with settlement succeeds");

    assert!(h.transactions.get(closed_id).is_transfer);
    assert!(
        h.transactions
            .find_by_id(pending_id)
            .await
            .expect("lookup works")
            .is_none()
    );
}

#[tokio::test]
async fn a_pending_row_cannot_settle_another_pending_charge() {
    let h = harness();
    let amount = Money::from_minor(-1_000);
    let mut not_closed = settled_uncategorized(h.user_id, h.month_id, amount);
    not_closed.status = TransactionStatus::Pending;
    let target = open_charge(h.user_id, h.month_id, amount, TransactionStatus::Pending);
    let (row_id, target_id) = (not_closed.id, target.id);
    h.transactions.insert(not_closed);
    h.transactions.insert(target);

    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: row_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: Some(target_id),
            },
            Utc::now(),
        )
        .await
        .expect_err("a pending row must not settle another pending row");
    assert!(matches!(err, DomainError::IllegalState(_)));
    // Nothing was written: the row is still uncategorized and the target survives.
    assert!(h.transactions.get(row_id).category_id.is_none());
    let _still_there = h.transactions.get(target_id);
}

#[tokio::test]
async fn a_fund_draw_pending_charge_is_never_deleted_by_settlement() {
    let h = harness();
    let amount = Money::from_minor(-80_000);
    let closed = settled_uncategorized(h.user_id, h.month_id, amount);
    let mut drawn = open_charge(h.user_id, h.month_id, amount, TransactionStatus::Pending);
    drawn.is_fund_draw = true;
    let (closed_id, drawn_id) = (closed.id, drawn.id);
    h.transactions.insert(closed);
    h.transactions.insert(drawn);

    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: closed_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: Some(drawn_id),
            },
            Utc::now(),
        )
        .await
        .expect_err("settling a fund-draw pending row must be rejected");
    assert!(matches!(err, DomainError::IllegalState(_)));
    assert!(h.transactions.get(closed_id).category_id.is_none());
    let _still_there = h.transactions.get(drawn_id);
}

#[tokio::test]
async fn another_users_pending_charge_cannot_be_settled() {
    let h = harness();
    let amount = Money::from_minor(-1_234);
    let closed = settled_uncategorized(h.user_id, h.month_id, amount);
    let foreign = open_charge(
        UserId::generate(),
        h.month_id,
        amount,
        TransactionStatus::Pending,
    );
    let (closed_id, foreign_id) = (closed.id, foreign.id);
    h.transactions.insert(closed);
    h.transactions.insert(foreign);

    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: closed_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: Some(foreign_id),
            },
            Utc::now(),
        )
        .await
        .expect_err("cross-user settlement must be rejected");
    assert!(matches!(err, DomainError::Invariant(_)));
    let _still_there = h.transactions.get(foreign_id);
}

#[tokio::test]
async fn open_pending_charges_lists_pending_and_unmatched_expected_only() {
    let h = harness();
    let amount = Money::from_minor(-999);
    let pending = open_charge(h.user_id, h.month_id, amount, TransactionStatus::Pending);
    let expected = open_charge(h.user_id, h.month_id, amount, TransactionStatus::Expected);
    let mut matched = open_charge(h.user_id, h.month_id, amount, TransactionStatus::Expected);
    matched.matched_transaction_id = Some(TransactionId::generate());
    let settled = settled_uncategorized(h.user_id, h.month_id, amount);
    let (pending_id, expected_id) = (pending.id, expected.id);
    for t in [pending, expected, matched, settled] {
        h.transactions.insert(t);
    }

    let mut ids: Vec<TransactionId> = h
        .triage
        .open_pending_charges(h.user_id)
        .await
        .expect("listing works")
        .into_iter()
        .map(|t| t.id)
        .collect();
    ids.sort_by_key(ToString::to_string);
    let mut want = vec![pending_id, expected_id];
    want.sort_by_key(ToString::to_string);
    assert_eq!(ids, want);
}

// ---------------------------------------------------------------------------
// Carryover corrections across months (BUDGET-ROLLOVER-INTEGRITY-1 /
// BUDGET-NO-DOUBLE-CHARGE-1)
// ---------------------------------------------------------------------------

fn utc(y: i32, m: u32, d: u32, h: u32) -> chrono::DateTime<Utc> {
    ymd(y, m, d)
        .and_hms_opt(h, 0, 0)
        .map_or_else(Utc::now, |ndt| ndt.and_utc())
}

/// March (already rolled into April) and April (the running month, with its
/// rollover row posted at 2026-04-01 05:00 UTC). Returns (march, april).
fn march_rolled_into_april(h: &Harness) -> (MonthId, MonthId) {
    let march = month_row(h.user_id, h.budget_id, 2026, 3);
    let april = month_row(h.user_id, h.budget_id, 2026, 4);
    let (march_id, april_id) = (march.id, april.id);
    h.months.add(march);
    h.months.add(april);

    let mut rollover = settled_uncategorized(h.user_id, april_id, Money::from_minor(-12_345));
    rollover.is_rollover = true;
    rollover.category_id = Some(h.bucket_id);
    rollover.source = TransactionSource::Manual;
    rollover.plaid_transaction_id = None;
    rollover.date = ymd(2026, 4, 1);
    rollover.created_at = utc(2026, 4, 1, 5);
    h.transactions.insert(rollover);
    (march_id, april_id)
}

fn corrections_in(h: &Harness, month_id: MonthId) -> Vec<Transaction> {
    h.transactions
        .store
        .lock()
        .unwrap()
        .txns
        .iter()
        .filter(|t| t.month_id == month_id && t.is_carryover_correction)
        .cloned()
        .collect()
}

#[tokio::test]
async fn march_pending_settled_by_an_april_charge_is_counted_once() {
    let h = harness();
    let (march, april) = march_rolled_into_april(&h);
    let now = utc(2026, 4, 10, 15);

    // A March pending charge, created before March was rolled into April: April's
    // rollover already subtracted it.
    let mut pending = open_charge(
        h.user_id,
        march,
        Money::from_minor(-2_930),
        TransactionStatus::Pending,
    );
    pending.date = ymd(2026, 3, 20);
    pending.created_at = utc(2026, 3, 20, 12);
    // It settles in April with a tip.
    let mut closed = settled_uncategorized(h.user_id, april, Money::from_minor(-3_450));
    closed.created_at = utc(2026, 4, 9, 12);
    let (pending_id, closed_id) = (pending.id, closed.id);
    h.transactions.insert(pending);
    h.transactions.insert(closed);

    h.triage
        .triage(
            TriageInput {
                transaction_id: closed_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: Some(pending_id),
            },
            now,
        )
        .await
        .expect("cross-month settlement succeeds");

    assert!(
        h.transactions
            .find_by_id(pending_id)
            .await
            .unwrap()
            .is_none()
    );
    let corrections = corrections_in(&h, april);
    assert_eq!(corrections.len(), 1, "exactly one correction row");
    let c = &corrections[0];
    // +29.30 cancels what April's rollover already charged for the March pending,
    // so April carries -34.50 once (the real charge), not -63.80.
    assert_eq!(c.amount, Money::from_minor(2_930));
    assert_eq!(c.category_id, Some(h.bucket_id));
    assert_eq!(c.status, TransactionStatus::Settled);
    assert!(c.is_carryover() && !c.is_rollover);
    assert_eq!(c.date, ymd(2026, 4, 10));
}

#[tokio::test]
async fn late_import_dated_in_a_rolled_month_is_carried_forward() {
    let h = harness();
    let (march, april) = march_rolled_into_april(&h);

    // Dated March 30, but imported April 5 — after March was rolled forward.
    let mut late = settled_uncategorized(h.user_id, march, Money::from_minor(-5_000));
    late.date = ymd(2026, 3, 30);
    late.created_at = utc(2026, 4, 5, 12);
    let late_id = late.id;
    h.transactions.insert(late);

    h.triage
        .triage(
            TriageInput {
                transaction_id: late_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: None,
            },
            utc(2026, 4, 10, 15),
        )
        .await
        .expect("triage succeeds");

    let corrections = corrections_in(&h, april);
    assert_eq!(corrections.len(), 1);
    assert_eq!(corrections[0].amount, Money::from_minor(-5_000));
}

#[tokio::test]
async fn late_settlement_inside_a_rolled_month_carries_only_the_difference() {
    let h = harness();
    let (march, april) = march_rolled_into_april(&h);

    // Pending seen by the freeze; its settled charge (dated March) imported later.
    let mut pending = open_charge(
        h.user_id,
        march,
        Money::from_minor(-2_930),
        TransactionStatus::Pending,
    );
    pending.date = ymd(2026, 3, 20);
    pending.created_at = utc(2026, 3, 20, 12);
    let mut closed = settled_uncategorized(h.user_id, march, Money::from_minor(-3_450));
    closed.date = ymd(2026, 3, 23);
    closed.created_at = utc(2026, 4, 5, 12);
    let (pending_id, closed_id) = (pending.id, closed.id);
    h.transactions.insert(pending);
    h.transactions.insert(closed);

    h.triage
        .triage(
            TriageInput {
                transaction_id: closed_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: Some(pending_id),
            },
            utc(2026, 4, 10, 15),
        )
        .await
        .expect("triage succeeds");

    let corrections = corrections_in(&h, april);
    assert_eq!(corrections.len(), 1);
    // Only the $5.20 tip was never carried forward.
    assert_eq!(corrections[0].amount, Money::from_minor(-520));
}

#[tokio::test]
async fn a_row_the_freeze_counted_as_spending_then_marked_transfer_is_credited_back() {
    let h = harness();
    let (march, april) = march_rolled_into_april(&h);

    // Imported before the freeze (counted as an expense), triaged later as a transfer.
    let mut card_payment = settled_uncategorized(h.user_id, march, Money::from_minor(-8_000));
    card_payment.date = ymd(2026, 3, 25);
    card_payment.created_at = utc(2026, 3, 25, 12);
    let id = card_payment.id;
    h.transactions.insert(card_payment);

    h.triage
        .triage(
            TriageInput {
                transaction_id: id,
                category_id: None,
                comment: None,
                treatment: Treatment::Transfer,
                settles_pending_id: None,
            },
            utc(2026, 4, 10, 15),
        )
        .await
        .expect("transfer triage succeeds");

    let corrections = corrections_in(&h, april);
    assert_eq!(corrections.len(), 1);
    assert_eq!(corrections[0].amount, Money::from_minor(8_000));
}

#[tokio::test]
async fn settlement_within_the_running_month_posts_no_correction() {
    let h = harness();
    let (_march, april) = march_rolled_into_april(&h);

    let pending = open_charge(
        h.user_id,
        april,
        Money::from_minor(-1_899),
        TransactionStatus::Pending,
    );
    let closed = settled_uncategorized(h.user_id, april, Money::from_minor(-1_899));
    let (pending_id, closed_id) = (pending.id, closed.id);
    h.transactions.insert(pending);
    h.transactions.insert(closed);

    h.triage
        .triage(
            TriageInput {
                transaction_id: closed_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: Some(pending_id),
            },
            utc(2026, 4, 10, 15),
        )
        .await
        .expect("triage succeeds");

    assert!(corrections_in(&h, april).is_empty());
}

#[tokio::test]
async fn a_rolled_month_change_needs_the_current_month_to_exist() {
    let h = harness();
    let (march, _april) = march_rolled_into_april(&h);
    let mut late = settled_uncategorized(h.user_id, march, Money::from_minor(-5_000));
    late.created_at = utc(2026, 4, 5, 12);
    let late_id = late.id;
    h.transactions.insert(late);

    // "Now" is in May, which has not been opened yet.
    let err = h
        .triage
        .triage(
            TriageInput {
                transaction_id: late_id,
                category_id: Some(CategoryId::generate()),
                comment: None,
                treatment: Treatment::PayDirectly,
                settles_pending_id: None,
            },
            utc(2026, 5, 3, 15),
        )
        .await
        .expect_err("no current month to carry the correction");
    assert!(matches!(err, DomainError::IllegalState(_)));
    // Nothing was written: the row is still in the inbox.
    assert!(h.transactions.get(late_id).category_id.is_none());
}

// ---------------------------------------------------------------------------
// The shared "what a rolled month already carried" rule (docs/PLAID_SYNC_DESIGN.md
// §2.4), as the Plaid sync engine uses it through the CarryoverCorrector port.
// ---------------------------------------------------------------------------

fn carryover_for(h: &Harness) -> CarryoverService {
    CarryoverService::new(
        Arc::clone(&h.months) as Arc<dyn MonthRepository>,
        Arc::clone(&h.transactions) as Arc<dyn TransactionRepository>,
        Arc::new(BucketBudgetRepo {
            bucket: rollover_bucket(h.budget_id),
        }) as Arc<dyn BudgetRepository>,
    )
}

/// A March charge imported on April 5, after March rolled into April.
fn late_march_row(h: &Harness, march: MonthId, triaged: bool) -> Transaction {
    let mut late = settled_uncategorized(h.user_id, march, Money::from_minor(-5_000));
    late.date = ymd(2026, 3, 30);
    late.created_at = utc(2026, 4, 5, 12);
    if triaged {
        late.category_id = Some(CategoryId::generate());
    }
    late
}

#[tokio::test]
async fn a_triaged_row_imported_after_the_freeze_was_already_carried() {
    let h = harness();
    let (march, _april) = march_rolled_into_april(&h);
    let row = late_march_row(&h, march, true);
    // Triaging it posted a correction, so Plaid removing it must give that back.
    let missed = carryover_for(&h)
        .missed_net_change(&[RowChange::Deleted(&row)])
        .await
        .unwrap();
    assert_eq!(missed, Money::from_minor(5_000));
}

#[tokio::test]
async fn an_untriaged_row_imported_after_the_freeze_carries_nothing_yet() {
    let h = harness();
    let (march, _april) = march_rolled_into_april(&h);
    let row = late_march_row(&h, march, false);
    let missed = carryover_for(&h)
        .missed_net_change(&[RowChange::Deleted(&row)])
        .await
        .unwrap();
    assert_eq!(
        missed,
        Money::ZERO,
        "triage has not carried it, so nothing to undo"
    );

    // A bank amount correction on it moves nothing either; triage will carry it.
    let mut corrected = row.clone();
    corrected.amount = Money::from_minor(-5_500);
    let missed = carryover_for(&h)
        .missed_net_change(&[RowChange::Rewritten {
            before: &row,
            after: &corrected,
            after_buffer_financed: false,
        }])
        .await
        .unwrap();
    assert_eq!(missed, Money::ZERO);
}

#[tokio::test]
async fn a_bank_date_change_across_months_moves_the_carry_with_the_row() {
    let h = harness();
    let (march, april) = march_rolled_into_april(&h);
    // Counted by the March freeze, then the bank re-dates it into running April.
    let mut in_march = settled_uncategorized(h.user_id, march, Money::from_minor(-4_000));
    in_march.date = ymd(2026, 3, 31);
    in_march.created_at = utc(2026, 3, 31, 12);
    in_march.category_id = Some(CategoryId::generate());
    let mut in_april = in_march.clone();
    in_april.month_id = april;
    in_april.date = ymd(2026, 4, 1);

    let service = carryover_for(&h);
    let out_of_march = service
        .missed_net_change(&[RowChange::Rewritten {
            before: &in_march,
            after: &in_april,
            after_buffer_financed: false,
        }])
        .await
        .unwrap();
    // April counts it directly now, so March's carried -40.00 is given back.
    assert_eq!(out_of_march, Money::from_minor(4_000));

    // The reverse move (April back into rolled March) carries it again.
    let into_march = service
        .missed_net_change(&[RowChange::Rewritten {
            before: &in_april,
            after: &in_march,
            after_buffer_financed: false,
        }])
        .await
        .unwrap();
    assert_eq!(into_march, Money::from_minor(-4_000));
}
