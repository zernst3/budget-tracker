//! Integration tests for [`SeaOrmPlaidSyncEngine`] (`SPEC §6`, build step 8).
//!
//! Fully MOCKED Plaid — NO live call (`SPEC §6`). A scripted [`MockPlaidApi`]
//! returns pre-canned `/transactions/sync` pages; in-memory repository fakes
//! stand in for Postgres. The tests prove the load-bearing sync invariants:
//!   - the genesis cutover guard skips pre-`tracking_start_date` rows
//!     (`BUDGET-CUTOVER-1`);
//!   - the Plaid sign is flipped at the mapper boundary (Plaid positive-outflow
//!     -> internal negative-expense, `BUDGET-PLAID-SIGN-1`);
//!   - status follows Plaid `pending` (excluded) vs settled (included),
//!     `SPEC §4.4`;
//!   - re-running sync is idempotent (dedup by `plaid_transaction_id`);
//!   - the pending->settled transition removes the superseded pending row;
//!   - `removed` deletes the row (settlement reverses via the predicate,
//!     `BUDGET-SETTLE-ON-MATCH-1`);
//!   - multi-page cursor sync loops until `has_more = false`.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]
#![allow(clippy::panic)]

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;

use budget_domain::account::Account;
use budget_domain::carryover::{CarryoverCorrector, RowChange};
use budget_domain::enums::{MonthStatus, TransactionStatus};
use budget_domain::ids::{AccountId, BudgetId, MonthId, PlaidItemId, TransactionId, UserId};
use budget_domain::month::Month;
use budget_domain::plaid_api::{
    AccessTokenExchange, LinkToken, LinkTokenRequest, PlaidApi, PlaidError, PlaidSyncEngine,
    PlaidSyncPage, PlaidTransaction,
};
use budget_domain::plaid_item::PlaidItem;
use budget_domain::projections::CategorySpent;
use budget_domain::repositories::{MonthRepository, PlaidItemRepository, TransactionRepository};
use budget_domain::transaction::Transaction;
use budget_domain::uow::{UnitOfWork, UowFuture, UowProvider};
use budget_domain::{CategoryId, RepositoryError};

use budget_infrastructure::SeaOrmPlaidSyncEngine;

// ---------------------------------------------------------------------------
// UoW fakes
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

// ---------------------------------------------------------------------------
// Scripted mock PlaidApi (no network)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockPlaidApi {
    /// Pages returned for cursor=Some/None sync calls, in order. The reconcile
    /// re-pull (cursor=None at the end) consumes the LAST queued page if present.
    pages: Mutex<Vec<PlaidSyncPage>>,
    /// The page returned for the reconcile re-pull (cursor=None) AFTER the loop.
    reconcile_page: Mutex<Option<PlaidSyncPage>>,
    /// Count of sync calls (to assert multi-page looping).
    sync_calls: Mutex<usize>,
}

#[async_trait]
impl PlaidApi for MockPlaidApi {
    async fn create_link_token(
        &self,
        _request: &LinkTokenRequest,
    ) -> Result<LinkToken, PlaidError> {
        Ok(LinkToken("unused".to_owned()))
    }

    async fn exchange_public_token(
        &self,
        _public_token: &str,
    ) -> Result<AccessTokenExchange, PlaidError> {
        Ok(AccessTokenExchange {
            access_token: "unused".to_owned(),
            plaid_item_id: "unused".to_owned(),
        })
    }

    async fn transactions_sync(
        &self,
        _access_token: &str,
        cursor: Option<&str>,
    ) -> Result<PlaidSyncPage, PlaidError> {
        *self.sync_calls.lock().map_err(map_poison)? += 1;
        // A cursor=None call AFTER the loop pages are exhausted is the reconcile
        // re-pull.
        let mut pages = self.pages.lock().map_err(map_poison)?;
        if pages.is_empty() {
            // Reconcile re-pull or empty: return the reconcile page or an empty one.
            let recon = self.reconcile_page.lock().map_err(map_poison)?.take();
            return Ok(recon.unwrap_or_else(empty_page));
        }
        // Cursor-loop page.
        let _ = cursor;
        Ok(pages.remove(0))
    }
}

fn map_poison<T>(_e: std::sync::PoisonError<T>) -> PlaidError {
    PlaidError::Api("test mutex poisoned".to_owned())
}

fn empty_page() -> PlaidSyncPage {
    PlaidSyncPage {
        added: vec![],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "end".to_owned(),
        has_more: false,
    }
}

// ---------------------------------------------------------------------------
// In-memory repository fakes
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeTxnRepo {
    rows: Mutex<Vec<Transaction>>,
}

#[async_trait]
impl TransactionRepository for FakeTxnRepo {
    async fn find_by_id(&self, id: TransactionId) -> Result<Option<Transaction>, RepositoryError> {
        Ok(self
            .rows
            .lock()
            .map_err(poisoned)?
            .iter()
            .find(|t| t.id == id)
            .cloned())
    }

    async fn list_open_pending_charges(
        &self,
        user_id: UserId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        Ok(self
            .rows
            .lock()
            .map_err(poisoned)?
            .iter()
            .filter(|t| {
                t.user_id == user_id
                    && (t.status == TransactionStatus::Pending
                        || (t.status == TransactionStatus::Expected
                            && t.matched_transaction_id.is_none()))
            })
            .cloned()
            .collect())
    }

    async fn list_for_month(&self, month_id: MonthId) -> Result<Vec<Transaction>, RepositoryError> {
        Ok(self
            .rows
            .lock()
            .map_err(poisoned)?
            .iter()
            .filter(|t| t.month_id == month_id)
            .cloned()
            .collect())
    }

    async fn list_pending_inbox(
        &self,
        _user_id: UserId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        Ok(vec![])
    }

    async fn list_for_category_in_month(
        &self,
        month_id: MonthId,
        category_id: CategoryId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        Ok(self
            .rows
            .lock()
            .map_err(poisoned)?
            .iter()
            .filter(|t| t.month_id == month_id && t.category_id == Some(category_id))
            .cloned()
            .collect())
    }

    async fn find_rollover_for_month(
        &self,
        month_id: MonthId,
    ) -> Result<Option<Transaction>, RepositoryError> {
        Ok(self
            .rows
            .lock()
            .map_err(poisoned)?
            .iter()
            .find(|t| t.month_id == month_id && t.is_rollover)
            .cloned())
    }

    async fn find_by_plaid_transaction_id(
        &self,
        plaid_transaction_id: &str,
    ) -> Result<Option<Transaction>, RepositoryError> {
        Ok(self
            .rows
            .lock()
            .map_err(poisoned)?
            .iter()
            .find(|t| t.plaid_transaction_id.as_deref() == Some(plaid_transaction_id))
            .cloned())
    }

    async fn list_expected_for_month(
        &self,
        month_id: MonthId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        Ok(self
            .rows
            .lock()
            .map_err(poisoned)?
            .iter()
            .filter(|t| t.month_id == month_id && t.status == TransactionStatus::Expected)
            .cloned()
            .collect())
    }

    async fn find_expected_matched_to(
        &self,
        real_transaction_id: TransactionId,
    ) -> Result<Option<Transaction>, RepositoryError> {
        Ok(self
            .rows
            .lock()
            .map_err(poisoned)?
            .iter()
            .find(|t| t.matched_transaction_id == Some(real_transaction_id))
            .cloned())
    }

    async fn category_spent_for_month(
        &self,
        _month_id: MonthId,
    ) -> Result<Vec<CategorySpent>, RepositoryError> {
        Ok(vec![])
    }

    async fn save(
        &self,
        transaction: &Transaction,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        // Upsert keyed on plaid_transaction_id (the dedup key) OR id.
        let mut rows = self.rows.lock().map_err(poisoned)?;
        if let Some(pos) = rows.iter().position(|t| {
            t.id == transaction.id
                || (transaction.plaid_transaction_id.is_some()
                    && t.plaid_transaction_id == transaction.plaid_transaction_id)
        }) {
            rows[pos] = transaction.clone();
        } else {
            rows.push(transaction.clone());
        }
        Ok(())
    }

    async fn delete(
        &self,
        id: TransactionId,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        self.rows.lock().map_err(poisoned)?.retain(|t| t.id != id);
        Ok(())
    }
}

struct FakeMonthRepo {
    months: Vec<Month>,
}

#[async_trait]
impl MonthRepository for FakeMonthRepo {
    async fn find_by_id(&self, id: MonthId) -> Result<Option<Month>, RepositoryError> {
        Ok(self.months.iter().find(|m| m.id == id).cloned())
    }

    async fn find_by_year_month(
        &self,
        user_id: UserId,
        year: i32,
        month: i32,
    ) -> Result<Option<Month>, RepositoryError> {
        Ok(self
            .months
            .iter()
            .find(|m| m.user_id == user_id && m.year == year && m.month == month)
            .cloned())
    }

    async fn find_latest(&self, _user_id: UserId) -> Result<Option<Month>, RepositoryError> {
        Ok(self.months.last().cloned())
    }

    async fn list_for_user(&self, user_id: UserId) -> Result<Vec<Month>, RepositoryError> {
        Ok(self
            .months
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
        Ok(month.clone())
    }

    async fn save(
        &self,
        _month: &Month,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
}

#[derive(Default)]
struct FakePlaidItemRepo {
    cursor: Mutex<Option<String>>,
    accounts: Mutex<HashMap<String, Account>>,
}

#[async_trait]
impl PlaidItemRepository for FakePlaidItemRepo {
    async fn find_by_id(&self, _id: PlaidItemId) -> Result<Option<PlaidItem>, RepositoryError> {
        Ok(None)
    }

    async fn list_for_user(&self, _user_id: UserId) -> Result<Vec<PlaidItem>, RepositoryError> {
        Ok(vec![])
    }

    async fn get_sync_cursor(&self, _id: PlaidItemId) -> Result<Option<String>, RepositoryError> {
        Ok(self.cursor.lock().map_err(poisoned)?.clone())
    }

    async fn update_sync_cursor(
        &self,
        _id: PlaidItemId,
        cursor: &str,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        *self.cursor.lock().map_err(poisoned)? = Some(cursor.to_owned());
        Ok(())
    }

    async fn save(
        &self,
        _item: &PlaidItem,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }

    async fn list_accounts(&self, _user_id: UserId) -> Result<Vec<Account>, RepositoryError> {
        Ok(vec![])
    }

    async fn find_account(&self, _id: AccountId) -> Result<Option<Account>, RepositoryError> {
        Ok(None)
    }

    async fn find_account_by_plaid_id(
        &self,
        plaid_account_id: &str,
    ) -> Result<Option<Account>, RepositoryError> {
        Ok(self
            .accounts
            .lock()
            .map_err(poisoned)?
            .get(plaid_account_id)
            .cloned())
    }

    async fn save_account(
        &self,
        _account: &Account,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Carryover port fake: records every change set, returns a preset correction
// ---------------------------------------------------------------------------

/// One recorded change: `(kind, stored plaid id, saved plaid id)`.
type RecordedChange = (&'static str, Option<String>, Option<String>);

#[derive(Default)]
struct RecordingCorrector {
    calls: Mutex<Vec<Vec<RecordedChange>>>,
    correction: Mutex<Option<Transaction>>,
}

#[async_trait]
impl CarryoverCorrector for RecordingCorrector {
    async fn correction_for(
        &self,
        changes: &[RowChange<'_>],
        _reason: &str,
        _now: chrono::DateTime<Utc>,
    ) -> Result<Option<Transaction>, budget_domain::DomainError> {
        let recorded = changes
            .iter()
            .map(|c| match c {
                RowChange::Rewritten { before, after, .. } => (
                    "rewritten",
                    before.plaid_transaction_id.clone(),
                    after.plaid_transaction_id.clone(),
                ),
                RowChange::Deleted(row) => ("deleted", row.plaid_transaction_id.clone(), None),
            })
            .collect();
        self.calls.lock().unwrap().push(recorded);
        Ok(self.correction.lock().unwrap().clone())
    }
}

// ---------------------------------------------------------------------------
// Builders
// ---------------------------------------------------------------------------

fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

fn month_row(user_id: UserId, year: i32, month: i32) -> Month {
    Month {
        id: MonthId::generate(),
        user_id,
        budget_id: BudgetId::generate(),
        year,
        month,
        status: MonthStatus::Open,
        opened_at: Utc::now(),
        closed_at: None,
    }
}

fn plaid_txn(id: &str, amount: Decimal, d: NaiveDate, pending: bool) -> PlaidTransaction {
    PlaidTransaction {
        transaction_id: id.to_owned(),
        account_id: "acct-1".to_owned(),
        amount,
        date: d,
        name: format!("merchant-{id}"),
        pending,
        pending_transaction_id: None,
        plaid_category: None,
    }
}

struct Harness {
    engine: SeaOrmPlaidSyncEngine,
    txns: Arc<FakeTxnRepo>,
    /// Shared with every later sync, so a row's month keeps its id.
    months: Arc<FakeMonthRepo>,
    user_id: UserId,
    carryover: Arc<RecordingCorrector>,
}

fn harness_with(pages: Vec<PlaidSyncPage>, reconcile: Option<PlaidSyncPage>) -> Harness {
    let user_id = UserId::generate();
    // Months for May + June 2026 so post-genesis rows resolve.
    let months = Arc::new(FakeMonthRepo {
        months: vec![month_row(user_id, 2026, 5), month_row(user_id, 2026, 6)],
    });
    let plaid = Arc::new(MockPlaidApi {
        pages: Mutex::new(pages),
        reconcile_page: Mutex::new(reconcile),
        sync_calls: Mutex::new(0),
    });
    let txns = Arc::new(FakeTxnRepo::default());
    let items = Arc::new(FakePlaidItemRepo::default());
    let uow = Arc::new(FakeUowProvider);
    let carryover = Arc::new(RecordingCorrector::default());
    let engine = SeaOrmPlaidSyncEngine::new(
        plaid,
        Arc::<FakeTxnRepo>::clone(&txns),
        Arc::<FakeMonthRepo>::clone(&months),
        items,
        uow,
        Arc::<RecordingCorrector>::clone(&carryover),
    );
    Harness {
        engine,
        txns,
        months,
        user_id,
        carryover,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn added_rows_flip_sign_land_uncategorized_and_status_from_pending() {
    // One settled debit (Plaid +25.00 -> internal -25.00, settled) and one
    // pending debit (Plaid +10.00 -> internal -10.00, pending/excluded).
    let page = PlaidSyncPage {
        added: vec![
            plaid_txn("t-settled", Decimal::new(2500, 2), date(2026, 6, 5), false),
            plaid_txn("t-pending", Decimal::new(1000, 2), date(2026, 6, 6), true),
        ],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c1".to_owned(),
        has_more: false,
    };
    let h = harness_with(vec![page], None);
    let summary = h
        .engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert_eq!(summary.added, 2);

    let rows = h.txns.rows.lock().unwrap();
    let settled = rows
        .iter()
        .find(|t| t.plaid_transaction_id.as_deref() == Some("t-settled"))
        .unwrap();
    // BUDGET-PLAID-SIGN-1: Plaid +25 -> internal -25 (expense).
    assert_eq!(settled.amount.as_decimal(), Decimal::new(-2500, 2));
    assert_eq!(settled.status, TransactionStatus::Settled);
    assert!(settled.category_id.is_none(), "lands uncategorized");

    let pending = rows
        .iter()
        .find(|t| t.plaid_transaction_id.as_deref() == Some("t-pending"))
        .unwrap();
    assert_eq!(pending.status, TransactionStatus::Pending);
}

#[tokio::test]
async fn cutover_guard_skips_pre_genesis_rows() {
    // tracking_start = 2026-06-01. A row dated 2026-05-31 must be skipped.
    let page = PlaidSyncPage {
        added: vec![
            plaid_txn("pre", Decimal::new(5000, 2), date(2026, 5, 31), false),
            plaid_txn("post", Decimal::new(5000, 2), date(2026, 6, 2), false),
        ],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c1".to_owned(),
        has_more: false,
    };
    let h = harness_with(vec![page], None);
    let summary = h
        .engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert_eq!(summary.added, 1, "only the post-genesis row is ingested");
    assert_eq!(summary.skipped_pre_genesis, 1);

    let rows = h.txns.rows.lock().unwrap();
    assert!(
        rows.iter()
            .all(|t| t.plaid_transaction_id.as_deref() != Some("pre")),
        "the pre-genesis row must never be ingested (BUDGET-CUTOVER-1)"
    );
}

#[tokio::test]
async fn re_running_sync_is_idempotent_no_duplicates() {
    let make_page = || PlaidSyncPage {
        added: vec![plaid_txn(
            "dup",
            Decimal::new(2000, 2),
            date(2026, 6, 5),
            false,
        )],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c1".to_owned(),
        has_more: false,
    };
    // First run inserts; second run sees the same id and dedups.
    let h = harness_with(vec![make_page(), make_page()], None);
    let item = PlaidItemId::generate();
    let s1 = h
        .engine
        .sync_item(item, h.user_id, "tok", date(2026, 6, 1), date(2026, 6, 8))
        .await
        .unwrap();
    assert_eq!(s1.added, 1);
    let s2 = h
        .engine
        .sync_item(item, h.user_id, "tok", date(2026, 6, 1), date(2026, 6, 8))
        .await
        .unwrap();
    assert_eq!(s2.added, 0, "the second run dedups by plaid_transaction_id");
    assert_eq!(
        h.txns.rows.lock().unwrap().len(),
        1,
        "no duplicate row created"
    );
}

#[tokio::test]
async fn pending_to_settled_modified_removes_superseded_pending_row() {
    // Page 1: a pending row arrives via `added`.
    let page1 = PlaidSyncPage {
        added: vec![plaid_txn(
            "p-1",
            Decimal::new(3000, 2),
            date(2026, 6, 5),
            true,
        )],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c1".to_owned(),
        has_more: false,
    };
    let h = harness_with(vec![page1], None);
    let item = PlaidItemId::generate();
    h.engine
        .sync_item(item, h.user_id, "tok", date(2026, 6, 1), date(2026, 6, 8))
        .await
        .unwrap();
    assert_eq!(h.txns.rows.lock().unwrap().len(), 1);

    // Page 2: the SETTLED version arrives under a NEW id, linking back to p-1.
    let mut settled = plaid_txn("s-1", Decimal::new(3000, 2), date(2026, 6, 5), false);
    settled.pending_transaction_id = Some("p-1".to_owned());
    let page2 = PlaidSyncPage {
        added: vec![],
        modified: vec![settled],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c2".to_owned(),
        has_more: false,
    };
    // Re-seed the mock with page2 for the second sync_item call.
    let h2_pages = vec![page2];
    // Reuse the same txn repo + month repo via a fresh engine over the same store.
    let plaid = Arc::new(MockPlaidApi {
        pages: Mutex::new(h2_pages),
        reconcile_page: Mutex::new(None),
        sync_calls: Mutex::new(0),
    });
    let months = FakeMonthRepo {
        months: vec![month_row(h.user_id, 2026, 6)],
    };
    let items = Arc::new(FakePlaidItemRepo::default());
    let uow = Arc::new(FakeUowProvider);
    let engine2 = SeaOrmPlaidSyncEngine::new(
        plaid,
        Arc::<FakeTxnRepo>::clone(&h.txns),
        Arc::new(months),
        items,
        uow,
        Arc::new(RecordingCorrector::default()),
    );
    engine2
        .sync_item(item, h.user_id, "tok", date(2026, 6, 1), date(2026, 6, 8))
        .await
        .unwrap();

    let rows = h.txns.rows.lock().unwrap();
    assert!(
        rows.iter()
            .all(|t| t.plaid_transaction_id.as_deref() != Some("p-1")),
        "the superseded pending row must be removed"
    );
    let s = rows
        .iter()
        .find(|t| t.plaid_transaction_id.as_deref() == Some("s-1"))
        .unwrap();
    assert_eq!(s.status, TransactionStatus::Settled);
    assert_eq!(rows.len(), 1, "exactly one row remains (counted once)");
}

#[tokio::test]
async fn removed_deletes_the_row() {
    // Insert a row, then remove it in a later page.
    let page1 = PlaidSyncPage {
        added: vec![plaid_txn(
            "r-1",
            Decimal::new(1500, 2),
            date(2026, 6, 5),
            false,
        )],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c1".to_owned(),
        has_more: false,
    };
    let h = harness_with(vec![page1], None);
    let item = PlaidItemId::generate();
    h.engine
        .sync_item(item, h.user_id, "tok", date(2026, 6, 1), date(2026, 6, 8))
        .await
        .unwrap();
    assert_eq!(h.txns.rows.lock().unwrap().len(), 1);

    let page2 = PlaidSyncPage {
        added: vec![],
        modified: vec![],
        removed: vec!["r-1".to_owned()],
        accounts: vec![],
        next_cursor: "c2".to_owned(),
        has_more: false,
    };
    let plaid = Arc::new(MockPlaidApi {
        pages: Mutex::new(vec![page2]),
        reconcile_page: Mutex::new(None),
        sync_calls: Mutex::new(0),
    });
    let months = FakeMonthRepo {
        months: vec![month_row(h.user_id, 2026, 6)],
    };
    let engine2 = SeaOrmPlaidSyncEngine::new(
        plaid,
        Arc::<FakeTxnRepo>::clone(&h.txns),
        Arc::new(months),
        Arc::new(FakePlaidItemRepo::default()),
        Arc::new(FakeUowProvider),
        Arc::new(RecordingCorrector::default()),
    );
    let summary = engine2
        .sync_item(item, h.user_id, "tok", date(2026, 6, 1), date(2026, 6, 8))
        .await
        .unwrap();
    assert_eq!(summary.removed, 1);
    assert!(
        h.txns.rows.lock().unwrap().is_empty(),
        "removed row deleted; predicate-based settlement reverses automatically"
    );
}

#[tokio::test]
async fn multi_page_cursor_loop_consumes_all_pages() {
    let page1 = PlaidSyncPage {
        added: vec![plaid_txn(
            "a",
            Decimal::new(1000, 2),
            date(2026, 6, 2),
            false,
        )],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c1".to_owned(),
        has_more: true,
    };
    let page2 = PlaidSyncPage {
        added: vec![plaid_txn(
            "b",
            Decimal::new(2000, 2),
            date(2026, 6, 3),
            false,
        )],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c2".to_owned(),
        has_more: false,
    };
    let h = harness_with(vec![page1, page2], None);
    let summary = h
        .engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert_eq!(
        summary.added, 2,
        "both pages applied (loop until has_more=false)"
    );
}

#[tokio::test]
async fn reconcile_window_clamps_to_genesis_and_skips_old_rows() {
    // The reconcile re-pull returns a pre-genesis row and an in-window row; only
    // the in-window post-genesis row is re-applied.
    let cursor_page = PlaidSyncPage {
        added: vec![],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c1".to_owned(),
        has_more: false,
    };
    let reconcile = PlaidSyncPage {
        added: vec![
            // pre-genesis (skipped by the clamp)
            plaid_txn("old", Decimal::new(9999, 2), date(2026, 5, 1), false),
            // in-window post-genesis
            plaid_txn("recent", Decimal::new(4242, 2), date(2026, 6, 7), false),
        ],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c2".to_owned(),
        has_more: false,
    };
    let h = harness_with(vec![cursor_page], Some(reconcile));
    let summary = h
        .engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    // Only the in-window row counts toward reconciled.
    assert_eq!(summary.reconciled, 1);
    let rows = h.txns.rows.lock().unwrap();
    assert!(
        rows.iter()
            .any(|t| t.plaid_transaction_id.as_deref() == Some("recent")),
        "the in-window row was reconciled in"
    );
    assert!(
        rows.iter()
            .all(|t| t.plaid_transaction_id.as_deref() != Some("old")),
        "the pre-genesis row is excluded by the reconcile clamp (BUDGET-CUTOVER-1)"
    );
}

/// A manual `expected` placeholder matched to `matched` (`SPEC §4.10`).
fn matched_placeholder(user_id: UserId, matched: TransactionId) -> Transaction {
    let now = Utc::now();
    Transaction {
        id: TransactionId::generate(),
        user_id,
        month_id: MonthId::generate(),
        category_id: None,
        account_id: None,
        date: date(2026, 6, 5),
        amount: budget_domain::Money::from_major(-800),
        description: "AirBnB (expected)".to_owned(),
        source: budget_domain::enums::TransactionSource::Manual,
        plaid_transaction_id: None,
        status: TransactionStatus::Expected,
        income_kind: None,
        is_rollover: false,
        is_fund_draw: false,
        is_carryover_correction: false,
        split_parent_id: None,
        held_label: None,
        local_name: None,
        matched_transaction_id: Some(matched),
        comment: None,
        is_transfer: false,
        plaid_category: None,
        created_at: now,
        updated_at: now,
    }
}

#[tokio::test]
async fn removed_after_match_restores_the_placeholder_via_stored_link() {
    // BUDGET-SETTLE-ON-MATCH-1 reverse path: a real Plaid charge has been matched
    // to an expected placeholder (matched_transaction_id set on the placeholder).
    // When Plaid `removed`s the real charge, the engine must read the stored link,
    // RESTORE the placeholder (clear the link), and delete the real row.
    let page1 = PlaidSyncPage {
        added: vec![plaid_txn(
            "real-1",
            Decimal::new(80000, 2),
            date(2026, 6, 5),
            false,
        )],
        modified: vec![],
        removed: vec![],
        accounts: vec![],
        next_cursor: "c1".to_owned(),
        has_more: false,
    };
    let h = harness_with(vec![page1], None);
    let item = PlaidItemId::generate();
    h.engine
        .sync_item(item, h.user_id, "tok", date(2026, 6, 1), date(2026, 6, 8))
        .await
        .unwrap();

    // The real charge is now stored; capture its id and link a placeholder to it.
    let real_id = {
        let rows = h.txns.rows.lock().unwrap();
        rows.iter()
            .find(|t| t.plaid_transaction_id.as_deref() == Some("real-1"))
            .unwrap()
            .id
    };
    let placeholder = matched_placeholder(h.user_id, real_id);
    let placeholder_id = placeholder.id;
    h.txns.rows.lock().unwrap().push(placeholder);

    // Plaid removes the real charge.
    let page2 = PlaidSyncPage {
        added: vec![],
        modified: vec![],
        removed: vec!["real-1".to_owned()],
        accounts: vec![],
        next_cursor: "c2".to_owned(),
        has_more: false,
    };
    let plaid = Arc::new(MockPlaidApi {
        pages: Mutex::new(vec![page2]),
        reconcile_page: Mutex::new(None),
        sync_calls: Mutex::new(0),
    });
    let months = FakeMonthRepo {
        months: vec![month_row(h.user_id, 2026, 6)],
    };
    let engine2 = SeaOrmPlaidSyncEngine::new(
        plaid,
        Arc::<FakeTxnRepo>::clone(&h.txns),
        Arc::new(months),
        Arc::new(FakePlaidItemRepo::default()),
        Arc::new(FakeUowProvider),
        Arc::new(RecordingCorrector::default()),
    );
    let summary = engine2
        .sync_item(item, h.user_id, "tok", date(2026, 6, 1), date(2026, 6, 8))
        .await
        .unwrap();
    assert_eq!(summary.removed, 1);

    let rows = h.txns.rows.lock().unwrap();
    // The real row is gone.
    assert!(
        rows.iter()
            .all(|t| t.plaid_transaction_id.as_deref() != Some("real-1")),
        "the removed real charge is deleted"
    );
    // The placeholder survives AND is restored (link cleared).
    let placeholder = rows.iter().find(|t| t.id == placeholder_id).unwrap();
    assert_eq!(
        placeholder.matched_transaction_id, None,
        "the reverse path clears the stored link"
    );
    assert!(
        !placeholder.is_matched_placeholder(),
        "the placeholder reserves budget again after un-match"
    );
}

// ---------------------------------------------------------------------------
// docs/PLAID_SYNC_DESIGN.md §2.3 / §2.4: raw facts only, decisions kept,
// pending rows taken over, carryover corrections posted with the page.
// ---------------------------------------------------------------------------

/// A second engine over `h`'s store (a later sync), reporting to `recorder`.
fn later_sync(
    h: &Harness,
    pages: Vec<PlaidSyncPage>,
    recorder: &Arc<RecordingCorrector>,
) -> SeaOrmPlaidSyncEngine {
    SeaOrmPlaidSyncEngine::new(
        Arc::new(MockPlaidApi {
            pages: Mutex::new(pages),
            reconcile_page: Mutex::new(None),
            sync_calls: Mutex::new(0),
        }),
        Arc::<FakeTxnRepo>::clone(&h.txns),
        Arc::<FakeMonthRepo>::clone(&h.months),
        Arc::new(FakePlaidItemRepo::default()),
        Arc::new(FakeUowProvider),
        Arc::<RecordingCorrector>::clone(recorder),
    )
}

fn page(
    added: Vec<PlaidTransaction>,
    modified: Vec<PlaidTransaction>,
    removed: Vec<&str>,
) -> PlaidSyncPage {
    PlaidSyncPage {
        added,
        modified,
        removed: removed.into_iter().map(str::to_owned).collect(),
        accounts: vec![],
        next_cursor: "c".to_owned(),
        has_more: false,
    }
}

/// Mark the only stored row as triaged by the user, created at `created_at`.
fn triage_only_row(h: &Harness, comment: &str, created_at: chrono::DateTime<Utc>) -> Transaction {
    let mut rows = h.txns.rows.lock().unwrap();
    assert_eq!(rows.len(), 1);
    rows[0].category_id = Some(CategoryId::generate());
    rows[0].comment = Some(comment.to_owned());
    rows[0].created_at = created_at;
    rows[0].clone()
}

#[tokio::test]
async fn a_settled_charge_takes_over_its_triaged_pending_row() {
    let h = harness_with(
        vec![page(
            vec![plaid_txn(
                "p-1",
                Decimal::new(2930, 2),
                date(2026, 6, 5),
                true,
            )],
            vec![],
            vec![],
        )],
        None,
    );
    h.engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    let created = Utc::now() - chrono::Duration::days(3);
    let pending = triage_only_row(&h, "sushi with Sam", created);

    // Plaid settles it under a NEW id with a tip, linking back to p-1, and
    // removes the pending id in the same page.
    let mut settled = plaid_txn("s-1", Decimal::new(3450, 2), date(2026, 6, 7), false);
    settled.pending_transaction_id = Some("p-1".to_owned());
    let recorder = Arc::new(RecordingCorrector::default());
    let summary = later_sync(
        &h,
        vec![page(vec![settled], vec![], vec!["p-1"])],
        &recorder,
    )
    .sync_item(
        PlaidItemId::generate(),
        h.user_id,
        "tok",
        date(2026, 6, 1),
        date(2026, 6, 8),
    )
    .await
    .unwrap();

    let rows = h.txns.rows.lock().unwrap();
    assert_eq!(rows.len(), 1, "one charge, counted once");
    let row = &rows[0];
    assert_eq!(row.id, pending.id, "the same row, so every link survives");
    assert_eq!(row.plaid_transaction_id.as_deref(), Some("s-1"));
    assert_eq!(row.status, TransactionStatus::Settled);
    assert_eq!(
        row.amount.as_decimal(),
        Decimal::new(-3450, 2),
        "settled amount, signed once"
    );
    assert_eq!(row.date, date(2026, 6, 7));
    assert_eq!(
        row.category_id, pending.category_id,
        "the user's category is kept"
    );
    assert_eq!(row.comment.as_deref(), Some("sushi with Sam"));
    assert_eq!(
        row.created_at, created,
        "created_at is kept for the freeze check"
    );
    assert_eq!(summary.added, 0);
    assert_eq!(summary.modified, 1);
    assert_eq!(summary.removed, 0, "the old pending id no longer exists");
    assert_eq!(
        *recorder.calls.lock().unwrap(),
        vec![vec![(
            "rewritten",
            Some("p-1".to_owned()),
            Some("s-1".to_owned())
        )]],
        "the take-over is reported for the carryover check"
    );
}

#[tokio::test]
async fn a_bank_correction_updates_raw_facts_and_keeps_every_decision() {
    let h = harness_with(
        vec![page(
            vec![plaid_txn(
                "m-1",
                Decimal::new(8000, 2),
                date(2026, 6, 3),
                false,
            )],
            vec![],
            vec![],
        )],
        None,
    );
    h.engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    let created = Utc::now() - chrono::Duration::days(5);
    {
        let mut rows = h.txns.rows.lock().unwrap();
        rows[0].is_transfer = true;
        rows[0].income_kind = None;
        rows[0].comment = Some("card payment".to_owned());
        rows[0].created_at = created;
    }

    let recorder = Arc::new(RecordingCorrector::default());
    let corrected = plaid_txn("m-1", Decimal::new(8250, 2), date(2026, 6, 3), false);
    later_sync(&h, vec![page(vec![], vec![corrected], vec![])], &recorder)
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();

    let rows = h.txns.rows.lock().unwrap();
    assert_eq!(
        rows[0].amount.as_decimal(),
        Decimal::new(-8250, 2),
        "the bank's new amount"
    );
    assert!(rows[0].is_transfer, "the transfer decision is kept");
    assert_eq!(rows[0].comment.as_deref(), Some("card payment"));
    assert_eq!(rows[0].created_at, created);
    assert_eq!(recorder.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_unchanged_reconcile_row_asks_for_no_correction() {
    let row = plaid_txn("u-1", Decimal::new(1200, 2), date(2026, 6, 4), false);
    let h = harness_with(vec![page(vec![row.clone()], vec![], vec![])], None);
    h.engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();

    let recorder = Arc::new(RecordingCorrector::default());
    later_sync(&h, vec![page(vec![], vec![row], vec![])], &recorder)
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert!(
        recorder.calls.lock().unwrap().is_empty(),
        "nothing moved, so the carryover check is skipped"
    );
}

#[tokio::test]
async fn the_carryover_correction_is_saved_with_its_page() {
    let h = harness_with(
        vec![page(
            vec![plaid_txn(
                "x-1",
                Decimal::new(4000, 2),
                date(2026, 5, 28),
                true,
            )],
            vec![],
            vec![],
        )],
        None,
    );
    h.engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 5, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert!(
        h.carryover.calls.lock().unwrap().is_empty(),
        "brand-new rows never ask for a carryover correction"
    );
    let mut correction = h.txns.rows.lock().unwrap()[0].clone();
    correction.id = TransactionId::generate();
    correction.plaid_transaction_id = None;
    correction.description = "Prior-month carryover correction".to_owned();
    correction.is_carryover_correction = true;

    let recorder = Arc::new(RecordingCorrector::default());
    *recorder.correction.lock().unwrap() = Some(correction.clone());
    // Plaid cancels the pending charge.
    let summary = later_sync(&h, vec![page(vec![], vec![], vec!["x-1"])], &recorder)
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 5, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();

    assert_eq!(summary.removed, 1);
    assert_eq!(
        *recorder.calls.lock().unwrap(),
        vec![vec![("deleted", Some("x-1".to_owned()), None)]]
    );
    let rows = h.txns.rows.lock().unwrap();
    assert_eq!(
        rows.len(),
        1,
        "the cancelled charge is gone, the correction saved"
    );
    assert_eq!(rows[0].id, correction.id);
    assert!(rows[0].is_carryover_correction);
}

#[tokio::test]
async fn a_pending_removal_on_an_earlier_page_still_hands_its_row_to_the_settled_charge() {
    // Plaid only promises the pending `removed` and the settled `added` land in
    // the same update, not the same page. The whole update is applied at once,
    // so the triaged pending row survives to be taken over.
    let h = harness_with(
        vec![page(
            vec![plaid_txn(
                "p-1",
                Decimal::new(2930, 2),
                date(2026, 6, 5),
                true,
            )],
            vec![],
            vec![],
        )],
        None,
    );
    h.engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    let pending = triage_only_row(&h, "sushi with Sam", Utc::now() - chrono::Duration::days(3));

    let mut first = page(vec![], vec![], vec!["p-1"]);
    first.has_more = true;
    let mut settled = plaid_txn("s-1", Decimal::new(3450, 2), date(2026, 6, 7), false);
    settled.pending_transaction_id = Some("p-1".to_owned());
    let second = page(vec![settled], vec![], vec![]);
    let recorder = Arc::new(RecordingCorrector::default());
    let summary = later_sync(&h, vec![first, second], &recorder)
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();

    let rows = h.txns.rows.lock().unwrap();
    assert_eq!(rows.len(), 1, "one charge, counted once");
    assert_eq!(rows[0].id, pending.id, "the pending row was taken over");
    assert_eq!(rows[0].plaid_transaction_id.as_deref(), Some("s-1"));
    assert_eq!(rows[0].category_id, pending.category_id, "category kept");
    assert_eq!(summary.removed, 0, "the old pending id no longer exists");
    assert_eq!(summary.modified, 1);
}

// ---------------------------------------------------------------------------
// Pre-Plaid hand-over (PLAID_SYNC_DESIGN §2.10)
// ---------------------------------------------------------------------------

/// A charge entered before the switch (CSV import or Paste Pending): manual,
/// no Plaid id, no account, triaged by the user.
fn legacy_row(
    h: &Harness,
    status: TransactionStatus,
    d: NaiveDate,
    amount: Decimal,
    description: &str,
) -> Transaction {
    let now = Utc::now();
    let month_id = h
        .months
        .months
        .iter()
        .find(|m| m.year == 2026 && m.month == 6)
        .unwrap()
        .id;
    let row = Transaction {
        id: TransactionId::generate(),
        user_id: h.user_id,
        month_id,
        category_id: Some(CategoryId::generate()),
        account_id: None,
        date: d,
        amount: budget_domain::Money::from_decimal(-amount),
        description: description.to_owned(),
        source: budget_domain::enums::TransactionSource::Manual,
        plaid_transaction_id: None,
        status,
        income_kind: None,
        is_rollover: false,
        is_fund_draw: false,
        is_carryover_correction: false,
        split_parent_id: None,
        held_label: None,
        local_name: None,
        matched_transaction_id: None,
        comment: Some("entered before Plaid".to_owned()),
        is_transfer: false,
        plaid_category: None,
        created_at: now - chrono::Duration::days(2),
        updated_at: now,
    };
    h.txns.rows.lock().unwrap().push(row.clone());
    row
}

fn named(mut t: PlaidTransaction, name: &str) -> PlaidTransaction {
    name.clone_into(&mut t.name);
    t
}

/// A pre-switch pending charge whose Plaid twin is dated BEFORE the cutover
/// (and so would be skipped by the cutover guard) is still closed by it: one
/// row, the user's category kept, and the later settlement takes it over in turn.
#[tokio::test]
async fn a_pre_switch_pending_charge_is_closed_by_its_plaid_twin_and_counted_once() {
    let pending_twin = named(
        plaid_txn("p-legacy", Decimal::new(1927, 2), date(2026, 6, 4), true),
        "SQ SHARDA OFFICE SUPP",
    );
    let h = harness_with(vec![page(vec![pending_twin], vec![], vec![])], None);
    let legacy = legacy_row(
        &h,
        TransactionStatus::Pending,
        date(2026, 6, 4),
        Decimal::new(1927, 2),
        "SQ SHARDA OFFICE SUPP",
    );

    let summary = h
        .engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 5), // the cutover is AFTER the twin's date
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert_eq!(summary.adopted, 1);
    assert_eq!(summary.added, 0, "not a second row");
    {
        let rows = h.txns.rows.lock().unwrap();
        assert_eq!(rows.len(), 1, "counted once");
        let row = &rows[0];
        assert_eq!(row.id, legacy.id, "the same row, so links survive");
        assert_eq!(row.plaid_transaction_id.as_deref(), Some("p-legacy"));
        assert_eq!(row.category_id, legacy.category_id, "category kept");
        assert_eq!(row.comment.as_deref(), Some("entered before Plaid"));
        assert_eq!(row.amount.as_decimal(), Decimal::new(-1927, 2));
    }

    // It now settles like any Plaid pending charge.
    let mut settled = named(
        plaid_txn("s-legacy", Decimal::new(1927, 2), date(2026, 6, 6), false),
        "SQ SHARDA OFFICE SUPP",
    );
    settled.pending_transaction_id = Some("p-legacy".to_owned());
    let recorder = Arc::new(RecordingCorrector::default());
    later_sync(
        &h,
        vec![page(vec![settled], vec![], vec!["p-legacy"])],
        &recorder,
    )
    .sync_item(
        PlaidItemId::generate(),
        h.user_id,
        "tok",
        date(2026, 6, 5),
        date(2026, 6, 8),
    )
    .await
    .unwrap();
    let rows = h.txns.rows.lock().unwrap();
    assert_eq!(rows.len(), 1, "still counted once after settling");
    assert_eq!(rows[0].id, legacy.id);
    assert_eq!(rows[0].status, TransactionStatus::Settled);
    assert_eq!(rows[0].plaid_transaction_id.as_deref(), Some("s-legacy"));
    assert_eq!(rows[0].category_id, legacy.category_id);
}

/// A settled CSV row dated on the cutover day is taken over by the settled
/// Plaid charge only when the merchant words overlap; a same-amount charge from
/// a different merchant lands as its own row.
#[tokio::test]
async fn a_cutover_day_csv_row_is_taken_over_only_by_the_same_merchant() {
    let same = named(
        plaid_txn("s-food", Decimal::new(5750, 2), date(2026, 6, 5), false),
        "FOODTOWN #123",
    );
    let other = named(
        plaid_txn("s-gas", Decimal::new(6000, 2), date(2026, 6, 5), false),
        "SHELL OIL 5544",
    );
    let h = harness_with(vec![page(vec![same, other], vec![], vec![])], None);
    let food = legacy_row(
        &h,
        TransactionStatus::Settled,
        date(2026, 6, 5),
        Decimal::new(5750, 2),
        "FOODTOWN",
    );
    let teacher = legacy_row(
        &h,
        TransactionStatus::Settled,
        date(2026, 6, 5),
        Decimal::new(6000, 2),
        "SINGING TEACHER",
    );

    let summary = h
        .engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 5),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert_eq!(summary.adopted, 1);
    assert_eq!(summary.added, 1, "the gas charge is new");
    let rows = h.txns.rows.lock().unwrap();
    assert_eq!(rows.len(), 3);
    let food_now = rows.iter().find(|t| t.id == food.id).unwrap();
    assert_eq!(food_now.plaid_transaction_id.as_deref(), Some("s-food"));
    assert_eq!(food_now.category_id, food.category_id);
    let teacher_now = rows.iter().find(|t| t.id == teacher.id).unwrap();
    assert_eq!(
        teacher_now.plaid_transaction_id, None,
        "cash paid by hand is not merged with a card charge of the same amount"
    );
}

/// A Plaid charge that does not plausibly match (different amount, no shared
/// words) leaves the pre-switch pending row open for the user to remove.
#[tokio::test]
async fn a_weak_match_adopts_nothing() {
    let h = harness_with(
        vec![page(
            vec![named(
                plaid_txn("p-x", Decimal::new(4400, 2), date(2026, 6, 6), true),
                "NETFLIX.COM",
            )],
            vec![],
            vec![],
        )],
        None,
    );
    let legacy = legacy_row(
        &h,
        TransactionStatus::Pending,
        date(2026, 6, 5),
        Decimal::new(12500, 2),
        "USPS PO BOXES ONLINE",
    );
    let summary = h
        .engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 5),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert_eq!(summary.adopted, 0);
    assert_eq!(summary.added, 1);
    let rows = h.txns.rows.lock().unwrap();
    let still = rows.iter().find(|t| t.id == legacy.id).unwrap();
    assert_eq!(still.status, TransactionStatus::Pending);
    assert_eq!(still.plaid_transaction_id, None);
}

/// Regression (Sandbox run 2026-12-09): a pasted "AMAZON RETAIL" $8.82 was
/// handed to an unrelated "Amazon.com*..." $11.28. A different amount is accepted
/// only when every merchant word matches (a tip on the same restaurant).
#[tokio::test]
async fn a_near_amount_needs_every_merchant_word_to_match() {
    let h = harness_with(
        vec![page(
            vec![
                named(
                    plaid_txn("s-amzn", Decimal::new(1128, 2), date(2026, 6, 6), false),
                    "Amazon.com*BEXCXXXFX",
                ),
                named(
                    plaid_txn("s-deli", Decimal::new(1525, 2), date(2026, 6, 6), false),
                    "LUHV VEGAN DELI PHILADELPHIA",
                ),
            ],
            vec![],
            vec![],
        )],
        None,
    );
    let amazon = legacy_row(
        &h,
        TransactionStatus::Pending,
        date(2026, 6, 5),
        Decimal::new(882, 2),
        "AMAZON RETAIL SEATTLE WA",
    );
    let deli = legacy_row(
        &h,
        TransactionStatus::Pending,
        date(2026, 6, 5),
        Decimal::new(1296, 2),
        "SQ LUHV VEGAN DELI",
    );
    let summary = h
        .engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 5),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert_eq!(summary.adopted, 1, "only the tipped deli charge");
    let rows = h.txns.rows.lock().unwrap();
    let deli_now = rows.iter().find(|t| t.id == deli.id).unwrap();
    assert_eq!(deli_now.plaid_transaction_id.as_deref(), Some("s-deli"));
    assert_eq!(
        deli_now.amount.as_decimal(),
        Decimal::new(-1525, 2),
        "tip included"
    );
    let amazon_now = rows.iter().find(|t| t.id == amazon.id).unwrap();
    assert_eq!(amazon_now.plaid_transaction_id, None, "left for the user");
    assert_eq!(amazon_now.status, TransactionStatus::Pending);
    assert!(
        rows.iter()
            .any(|t| t.plaid_transaction_id.as_deref() == Some("s-amzn") && t.id != amazon.id),
        "the unrelated Amazon charge lands as its own row"
    );
}

/// A settled CSV row carries a `csv:` duplicate-check key in the Plaid-id
/// column; on the cutover day it is still handed to its Plaid charge.
#[tokio::test]
async fn a_cutover_day_csv_row_with_its_dedup_key_is_taken_over() {
    let h = harness_with(
        vec![page(
            vec![named(
                plaid_txn("s-spot", Decimal::new(1265, 2), date(2026, 6, 5), false),
                "Spotify",
            )],
            vec![],
            vec![],
        )],
        None,
    );
    let csv = legacy_row(
        &h,
        TransactionStatus::Settled,
        date(2026, 6, 5),
        Decimal::new(1265, 2),
        "Spotify P4A32F8111 open.spotify.NY",
    );
    h.txns.rows.lock().unwrap()[0].plaid_transaction_id = Some("csv:5f1e".to_owned());
    let summary = h
        .engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 5),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert_eq!(summary.adopted, 1);
    let rows = h.txns.rows.lock().unwrap();
    assert_eq!(rows.len(), 1, "counted once");
    assert_eq!(rows[0].id, csv.id);
    assert_eq!(rows[0].plaid_transaction_id.as_deref(), Some("s-spot"));
}

// ---------------------------------------------------------------------------
// Split payments and held money (§2.11): a bank sync keeps both decisions, and
// a payment Plaid takes back takes its parts with it.
// ---------------------------------------------------------------------------

/// One synced inflow `id` of $3,308.71, returned as stored.
fn synced_payment(h: &Harness, id: &str) -> Transaction {
    let rows = h.txns.rows.lock().unwrap();
    rows.iter()
        .find(|t| t.plaid_transaction_id.as_deref() == Some(id))
        .cloned()
        .expect("synced")
}

#[tokio::test]
async fn a_bank_sync_keeps_a_hold_and_a_split() {
    let h = harness_with(
        vec![page(
            vec![
                plaid_txn("dep-1", Decimal::new(-263_000, 2), date(2026, 6, 3), false),
                plaid_txn("pay-1", Decimal::new(-330_871, 2), date(2026, 6, 4), false),
            ],
            vec![],
            vec![],
        )],
        None,
    );
    h.engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    let mut held = synced_payment(&h, "dep-1");
    let mut split = synced_payment(&h, "pay-1");
    held.is_transfer = true;
    held.held_label = Some("Sublet security deposit".to_owned());
    split.is_transfer = true;
    let mut part = split.clone();
    part.id = TransactionId::generate();
    part.plaid_transaction_id = None;
    part.is_transfer = false;
    part.split_parent_id = Some(split.id);
    {
        let mut rows = h.txns.rows.lock().unwrap();
        for row in rows.iter_mut() {
            if row.id == held.id {
                *row = held.clone();
            } else if row.id == split.id {
                *row = split.clone();
            }
        }
        rows.push(part.clone());
    }

    // The bank re-sends both rows with a new date.
    let recorder = Arc::new(RecordingCorrector::default());
    later_sync(
        &h,
        vec![page(
            vec![],
            vec![
                plaid_txn("dep-1", Decimal::new(-263_000, 2), date(2026, 6, 5), false),
                plaid_txn("pay-1", Decimal::new(-330_871, 2), date(2026, 6, 5), false),
            ],
            vec![],
        )],
        &recorder,
    )
    .sync_item(
        PlaidItemId::generate(),
        h.user_id,
        "tok",
        date(2026, 6, 1),
        date(2026, 6, 8),
    )
    .await
    .unwrap();

    let after_held = synced_payment(&h, "dep-1");
    assert_eq!(after_held.date, date(2026, 6, 5), "the bank's new date");
    assert_eq!(
        after_held.held_label.as_deref(),
        Some("Sublet security deposit")
    );
    assert!(after_held.is_transfer);
    let after_split = synced_payment(&h, "pay-1");
    assert!(after_split.is_transfer, "the split bank row stays excluded");
    let rows = h.txns.rows.lock().unwrap();
    assert!(
        rows.iter().any(|t| t.split_parent_id == Some(split.id)),
        "the part still points at its bank row"
    );
}

#[tokio::test]
async fn a_removed_split_payment_takes_its_parts_with_it() {
    let h = harness_with(
        vec![page(
            vec![plaid_txn(
                "pay-1",
                Decimal::new(-330_871, 2),
                date(2026, 6, 4),
                false,
            )],
            vec![],
            vec![],
        )],
        None,
    );
    h.engine
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    let mut parent = synced_payment(&h, "pay-1");
    parent.is_transfer = true;
    let parts: Vec<Transaction> = [67_871_i64, 263_000]
        .into_iter()
        .enumerate()
        .map(|(i, minor)| {
            let mut p = parent.clone();
            p.id = TransactionId::generate();
            p.plaid_transaction_id = Some(format!("part-{i}"));
            p.source = budget_domain::enums::TransactionSource::Manual;
            p.is_transfer = false;
            p.amount = budget_domain::money::Money::from_minor(minor);
            p.split_parent_id = Some(parent.id);
            p
        })
        .collect();
    {
        let mut rows = h.txns.rows.lock().unwrap();
        rows[0] = parent.clone();
        rows.extend(parts);
    }

    let recorder = Arc::new(RecordingCorrector::default());
    let summary = later_sync(&h, vec![page(vec![], vec![], vec!["pay-1"])], &recorder)
        .sync_item(
            PlaidItemId::generate(),
            h.user_id,
            "tok",
            date(2026, 6, 1),
            date(2026, 6, 8),
        )
        .await
        .unwrap();
    assert_eq!(summary.removed, 1);
    assert!(
        h.txns.rows.lock().unwrap().is_empty(),
        "the parts go with the payment"
    );
    let calls = recorder.calls.lock().unwrap();
    let deleted: Vec<_> = calls
        .iter()
        .flatten()
        .filter(|(kind, ..)| *kind == "deleted")
        .map(|(_, id, _)| id.clone())
        .collect();
    assert_eq!(
        deleted,
        vec![
            Some("part-0".to_owned()),
            Some("part-1".to_owned()),
            Some("pay-1".to_owned())
        ],
        "the carryover check sees the parts that counted, then the excluded bank row"
    );
}
