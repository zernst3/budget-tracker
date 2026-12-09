//! Integration tests for the `upload_bank_csv` server function
//! (`ORCH-NEW-PATH-TESTS-1`, `BUDGET-AUTH-GATE-1`, `ARCH-BOUNDARY-VALIDATION-1`,
//! `BUDGET-CUTOVER-1`).
//!
//! Exercises the real `#[server]` function inside a `FullstackContext` with
//! in-memory session + DB-free fakes (no Postgres required), verifying:
//! 1. Unauthenticated requests fail with HTTP 401 before touching state.
//! 2. Empty or oversized batches fail with HTTP 400 at the boundary.
//! 3. Valid uploads import rows on/after `tracking_start_date`, skip pre-cutover
//!    rows, deduplicate on repeat upload, and sanitize error labels for
//!    unrecognizable CSVs.
#![cfg(feature = "server")]
#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]
#![allow(clippy::panic)]

use std::any::Any;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{NaiveDate, Utc};
use dioxus::fullstack::FullstackContext;
use dioxus::prelude::ServerFnError;
use http::Request;
use tower_sessions::{MemoryStore, Session};

use budget_app_services::{
    AuthService, CarryoverService, FundService, MonthLifecycleService, TriageService,
    UnwiredIncomeStub,
};
use budget_domain::RepositoryError;
use budget_domain::auth::{WebauthnCredential, WebauthnCredentialRepository};
use budget_domain::budget::Budget;
use budget_domain::category::Category;
use budget_domain::enums::{Cadence, CategoryGrp, MonthStatus, TransactionStatus};
use budget_domain::fund::Fund;
use budget_domain::ids::{
    BudgetId, CategoryId, CategoryKey, FundId, MonthId, RepaymentObligationId, TransactionId,
    UserId,
};
use budget_domain::money::Money;
use budget_domain::month::Month;
use budget_domain::repayment_obligation::RepaymentObligation;
use budget_domain::repositories::{
    BudgetRepository, FundRepository, MonthRepository, TransactionRepository, UserRepository,
};
use budget_domain::transaction::Transaction;
use budget_domain::uow::{UnitOfWork, UowFuture, UowProvider};
use budget_domain::user::User;
use budget_domain::validated::Email;
use budget_infrastructure::WebauthnService;
use budget_infrastructure::auth::{Argon2idHasher, Rfc6238TotpService};
use budget_ui::server_state::{AppState, MonthViewState, TriageState};
use budget_ui::services::csv_import::{MAX_UPLOAD_FILE_BYTES, UploadedCsvFileDto, upload_bank_csv};

// ---------------------------------------------------------------------------
// Minimal DB-free in-memory fakes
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

struct FakeUserRepo {
    user: User,
}

#[async_trait]
impl UserRepository for FakeUserRepo {
    async fn find_by_id(&self, id: UserId) -> Result<Option<User>, RepositoryError> {
        Ok((id == self.user.id).then(|| self.user.clone()))
    }
    async fn find_by_email(&self, email: &str) -> Result<Option<User>, RepositoryError> {
        Ok((email == self.user.email.as_str()).then(|| self.user.clone()))
    }
    async fn save(&self, _u: &User, _uow: Option<&dyn UnitOfWork>) -> Result<(), RepositoryError> {
        Ok(())
    }
}

struct NoopCredentials;

#[async_trait]
impl WebauthnCredentialRepository for NoopCredentials {
    async fn list_for_user(
        &self,
        _user_id: UserId,
    ) -> Result<Vec<WebauthnCredential>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn find_by_credential_id(
        &self,
        _credential_id: &[u8],
    ) -> Result<Option<WebauthnCredential>, RepositoryError> {
        Ok(None)
    }
    async fn save(
        &self,
        _credential: &WebauthnCredential,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
}

struct FakeBudgetRepo {
    budget: Budget,
    other_bucket: Category,
}

#[async_trait]
impl BudgetRepository for FakeBudgetRepo {
    async fn find_by_id(&self, id: BudgetId) -> Result<Option<Budget>, RepositoryError> {
        Ok((id == self.budget.id).then(|| self.budget.clone()))
    }
    async fn find_active_for_date(
        &self,
        user_id: UserId,
        _date: NaiveDate,
    ) -> Result<Option<Budget>, RepositoryError> {
        Ok((user_id == self.budget.user_id).then(|| self.budget.clone()))
    }
    async fn find_current(&self, user_id: UserId) -> Result<Option<Budget>, RepositoryError> {
        Ok((user_id == self.budget.user_id).then(|| self.budget.clone()))
    }
    async fn list_for_user(&self, user_id: UserId) -> Result<Vec<Budget>, RepositoryError> {
        Ok(if user_id == self.budget.user_id {
            vec![self.budget.clone()]
        } else {
            Vec::new()
        })
    }
    async fn list_categories(&self, budget_id: BudgetId) -> Result<Vec<Category>, RepositoryError> {
        Ok(if budget_id == self.budget.id {
            vec![self.other_bucket.clone()]
        } else {
            Vec::new()
        })
    }
    async fn find_category(&self, id: CategoryId) -> Result<Option<Category>, RepositoryError> {
        Ok((id == self.other_bucket.id).then(|| self.other_bucket.clone()))
    }
    async fn find_rollover_bucket(
        &self,
        budget_id: BudgetId,
    ) -> Result<Option<Category>, RepositoryError> {
        Ok((budget_id == self.budget.id).then(|| self.other_bucket.clone()))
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

#[derive(Default)]
struct FakeMonthRepo {
    months: Mutex<Vec<Month>>,
}

#[async_trait]
impl MonthRepository for FakeMonthRepo {
    async fn find_by_id(&self, id: MonthId) -> Result<Option<Month>, RepositoryError> {
        let store = self.months.lock().map_err(poisoned)?;
        Ok(store.iter().find(|m| m.id == id).cloned())
    }
    async fn find_by_year_month(
        &self,
        user_id: UserId,
        year: i32,
        month: i32,
    ) -> Result<Option<Month>, RepositoryError> {
        let store = self.months.lock().map_err(poisoned)?;
        Ok(store
            .iter()
            .find(|m| m.user_id == user_id && m.year == year && m.month == month)
            .cloned())
    }
    async fn find_latest(&self, user_id: UserId) -> Result<Option<Month>, RepositoryError> {
        let store = self.months.lock().map_err(poisoned)?;
        Ok(store
            .iter()
            .filter(|m| m.user_id == user_id)
            .max_by_key(|m| (m.year, m.month))
            .cloned())
    }
    async fn list_for_user(&self, user_id: UserId) -> Result<Vec<Month>, RepositoryError> {
        let store = self.months.lock().map_err(poisoned)?;
        Ok(store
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
        let mut store = self.months.lock().map_err(poisoned)?;
        if let Some(existing) = store
            .iter()
            .find(|m| m.user_id == month.user_id && m.year == month.year && m.month == month.month)
        {
            return Ok(existing.clone());
        }
        store.push(month.clone());
        Ok(month.clone())
    }
    async fn save(
        &self,
        month: &Month,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        let mut store = self.months.lock().map_err(poisoned)?;
        if let Some(slot) = store.iter_mut().find(|m| m.id == month.id) {
            *slot = month.clone();
        } else {
            store.push(month.clone());
        }
        Ok(())
    }
}

#[derive(Default)]
struct FakeFundRepo;

#[async_trait]
impl FundRepository for FakeFundRepo {
    async fn find_by_id(&self, _id: FundId) -> Result<Option<Fund>, RepositoryError> {
        Ok(None)
    }
    async fn list_for_user(&self, _user_id: UserId) -> Result<Vec<Fund>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn save(
        &self,
        _fund: &Fund,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
    async fn find_obligation(
        &self,
        _id: RepaymentObligationId,
    ) -> Result<Option<RepaymentObligation>, RepositoryError> {
        Ok(None)
    }
    async fn list_active_obligations(
        &self,
        _user_id: UserId,
    ) -> Result<Vec<RepaymentObligation>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn find_obligation_for_transaction(
        &self,
        _transaction_id: TransactionId,
    ) -> Result<Option<RepaymentObligation>, RepositoryError> {
        Ok(None)
    }
    async fn find_deficit_obligation_for_month(
        &self,
        _month_id: MonthId,
    ) -> Result<Option<RepaymentObligation>, RepositoryError> {
        Ok(None)
    }
    async fn list_buffer_financed_transaction_ids(
        &self,
        _user_id: UserId,
    ) -> Result<Vec<TransactionId>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn save_obligation(
        &self,
        _obligation: &RepaymentObligation,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeTransactionRepo {
    txns: Mutex<Vec<Transaction>>,
}

#[async_trait]
impl TransactionRepository for FakeTransactionRepo {
    async fn find_by_id(&self, id: TransactionId) -> Result<Option<Transaction>, RepositoryError> {
        let store = self.txns.lock().map_err(poisoned)?;
        Ok(store.iter().find(|t| t.id == id).cloned())
    }
    async fn list_for_month(&self, month_id: MonthId) -> Result<Vec<Transaction>, RepositoryError> {
        let store = self.txns.lock().map_err(poisoned)?;
        Ok(store
            .iter()
            .filter(|t| t.month_id == month_id)
            .cloned()
            .collect())
    }
    async fn list_pending_inbox(
        &self,
        user_id: UserId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        let store = self.txns.lock().map_err(poisoned)?;
        let mut rows: Vec<Transaction> = store
            .iter()
            .filter(|t| {
                t.user_id == user_id
                    && t.status == TransactionStatus::Settled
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
        _month_id: MonthId,
        _category_id: CategoryId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn find_rollover_for_month(
        &self,
        month_id: MonthId,
    ) -> Result<Option<Transaction>, RepositoryError> {
        let store = self.txns.lock().map_err(poisoned)?;
        Ok(store
            .iter()
            .find(|t| t.month_id == month_id && t.is_rollover)
            .cloned())
    }
    async fn find_by_plaid_transaction_id(
        &self,
        plaid_transaction_id: &str,
    ) -> Result<Option<Transaction>, RepositoryError> {
        let store = self.txns.lock().map_err(poisoned)?;
        Ok(store
            .iter()
            .find(|t| t.plaid_transaction_id.as_deref() == Some(plaid_transaction_id))
            .cloned())
    }
    async fn list_expected_for_month(
        &self,
        _month_id: MonthId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn find_expected_matched_to(
        &self,
        _real_transaction_id: TransactionId,
    ) -> Result<Option<Transaction>, RepositoryError> {
        Ok(None)
    }
    async fn category_spent_for_month(
        &self,
        _month_id: MonthId,
    ) -> Result<Vec<budget_domain::CategorySpent>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn save(
        &self,
        transaction: &Transaction,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        let mut store = self.txns.lock().map_err(poisoned)?;
        if let Some(slot) = store.iter_mut().find(|t| t.id == transaction.id) {
            *slot = transaction.clone();
        } else {
            store.push(transaction.clone());
        }
        Ok(())
    }
    async fn delete(
        &self,
        id: TransactionId,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        let mut store = self.txns.lock().map_err(poisoned)?;
        store.retain(|t| t.id != id);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct TestHarness {
    user: User,
    app: AppState,
    month_view: MonthViewState,
    triage: TriageState,
    txns: Arc<FakeTransactionRepo>,
}

// Test fixture wiring: one linear construction of fakes and services; splitting it would
// scatter the setup without making it clearer.
#[allow(clippy::too_many_lines)]
fn build_harness() -> TestHarness {
    let user_id = UserId::generate();
    let cutover = NaiveDate::from_ymd_opt(2026, 12, 1).expect("date");
    let user = User {
        id: user_id,
        email: Email::try_new("zach@example.com").expect("email"),
        password_hash: "$argon2id$x".to_owned(),
        totp_secret: None,
        tracking_start_date: cutover,
        created_at: Utc::now(),
    };

    let budget_id = BudgetId::generate();
    let budget = Budget {
        id: budget_id,
        user_id,
        name: "December 2026".to_owned(),
        effective_from: cutover,
        effective_to: None,
        created_at: Utc::now(),
    };
    let other_id = CategoryId::generate();
    let other_bucket = Category {
        id: other_id,
        budget_id,
        category_key: CategoryKey::new(other_id.value()),
        name: "Other".to_owned(),
        amount: Money::from_minor(130_558),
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
    };

    let users = Arc::new(FakeUserRepo { user: user.clone() }) as Arc<dyn UserRepository>;
    let budgets = Arc::new(FakeBudgetRepo {
        budget,
        other_bucket,
    }) as Arc<dyn BudgetRepository>;
    let months = Arc::new(FakeMonthRepo::default());
    months.months.lock().unwrap().push(Month {
        id: MonthId::generate(),
        user_id,
        budget_id,
        year: 2026,
        month: 12,
        status: MonthStatus::Open,
        opened_at: Utc::now(),
        closed_at: None,
    });
    let months_dyn = Arc::clone(&months) as Arc<dyn MonthRepository>;
    let txns = Arc::new(FakeTransactionRepo::default());
    let txns_dyn = Arc::clone(&txns) as Arc<dyn TransactionRepository>;
    let funds = Arc::new(FakeFundRepo) as Arc<dyn FundRepository>;
    let uow = Arc::new(FakeUowProvider) as Arc<dyn UowProvider>;

    let auth = Arc::new(AuthService::new(
        Arc::clone(&users),
        Arc::new(NoopCredentials),
        Arc::new(Argon2idHasher::new()),
        Arc::new(Rfc6238TotpService::new()),
    ));
    let webauthn = Arc::new(
        WebauthnService::new("localhost", "http://localhost:8080", "Budget Tracker")
            .expect("webauthn"),
    );
    let app = AppState::new(users, auth, webauthn);

    let lifecycle = Arc::new(MonthLifecycleService::new(
        Arc::clone(&months_dyn),
        Arc::clone(&budgets),
        Arc::clone(&txns_dyn),
        Arc::clone(&funds),
        Arc::clone(&uow),
        Arc::new(UnwiredIncomeStub),
    ));
    let carryover = Arc::new(CarryoverService::new(
        Arc::clone(&months_dyn),
        Arc::clone(&txns_dyn),
        Arc::clone(&budgets),
    ));
    let month_view = MonthViewState::new(
        months_dyn,
        Arc::clone(&budgets),
        Arc::clone(&txns_dyn),
        Arc::clone(&funds),
        lifecycle,
    );
    let fund_svc = Arc::new(FundService::new(
        Arc::clone(&funds),
        Arc::clone(&txns_dyn),
        budgets,
        Arc::clone(&uow),
    ));
    let triage_svc = Arc::new(TriageService::new(txns_dyn, fund_svc, uow, carryover));
    let triage = TriageState::new(triage_svc, None);

    TestHarness {
        user,
        app,
        month_view,
        triage,
        txns,
    }
}

async fn make_context(harness: &TestHarness, authed: bool) -> FullstackContext {
    let store = Arc::new(MemoryStore::default());
    let session = Session::new(None, store, None);
    if authed {
        budget_infrastructure::mark_signed_in(&session, harness.user.id, chrono::Utc::now())
            .await
            .expect("mark the session signed in");
    }
    let mut req = Request::builder().uri("/").body(()).expect("req");
    req.extensions_mut().insert(session);
    req.extensions_mut().insert(harness.app.clone());
    req.extensions_mut().insert(harness.month_view.clone());
    req.extensions_mut().insert(harness.triage.clone());
    let (parts, ()) = req.into_parts();
    FullstackContext::new(parts)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn upload_bank_csv_rejects_unauthenticated_with_401() {
    let harness = build_harness();
    let ctx = make_context(&harness, false).await;
    let payload = vec![UploadedCsvFileDto {
        filename: "bofa.csv".to_owned(),
        content: "Date,Description,Amount\n12/02/2026,ShopRite,-42.50\n".to_owned(),
    }];

    let err = ctx
        .scope(upload_bank_csv(payload))
        .await
        .expect_err("unauthenticated upload must fail");
    assert!(
        matches!(err, ServerFnError::ServerError { code: 401, .. }),
        "expected 401 Unauthorized, got: {err:?}"
    );
    assert!(harness.txns.txns.lock().unwrap().is_empty());
}

#[tokio::test]
async fn upload_bank_csv_rejects_empty_and_oversized_batches_with_400() {
    let harness = build_harness();

    let ctx_empty = make_context(&harness, true).await;
    let err_empty = ctx_empty
        .scope(upload_bank_csv(vec![]))
        .await
        .expect_err("empty batch must fail");
    assert!(
        matches!(err_empty, ServerFnError::ServerError { code: 400, .. }),
        "expected 400 Bad Request, got: {err_empty:?}"
    );

    let ctx_big = make_context(&harness, true).await;
    let err_big = ctx_big
        .scope(upload_bank_csv(vec![UploadedCsvFileDto {
            filename: "huge.csv".to_owned(),
            content: "a".repeat(MAX_UPLOAD_FILE_BYTES + 1),
        }]))
        .await
        .expect_err("oversized batch must fail");
    assert!(
        matches!(err_big, ServerFnError::ServerError { code: 400, .. }),
        "expected 400 Bad Request, got: {err_big:?}"
    );
}

#[tokio::test]
async fn upload_bank_csv_imports_deduplicates_enforces_cutover_and_sanitizes_errors() {
    let harness = build_harness();
    let csv = "\
Transaction Date,Merchant Name,Amount
11/28/2026,PRE CUTOVER COFFEE,-5.50
12/02/2026,TRADER JOES #540,-64.25
12/03/2026,CON EDISON BILL PAY,-122.64
";
    let first_batch = vec![
        UploadedCsvFileDto {
            filename: "/Users/zach/Downloads/Checking_987654321.csv".to_owned(),
            content: csv.to_owned(),
        },
        UploadedCsvFileDto {
            filename: "C:\\tmp\\Card_123456789_junk.csv".to_owned(),
            content: "Not,A,Bank,Header\nfoo,bar,baz,qux\n".to_owned(),
        },
    ];

    let ctx1 = make_context(&harness, true).await;
    let res1 = ctx1
        .scope(upload_bank_csv(first_batch))
        .await
        .expect("upload succeeds");
    assert_eq!(res1.folder, "upload");
    assert_eq!(res1.files_processed, 1);
    assert_eq!(res1.imported, 2);
    assert_eq!(res1.skipped_before_cutover, 1);
    assert_eq!(res1.skipped_duplicates, 0);
    assert_eq!(res1.pending_inbox_size, 2);
    assert_eq!(res1.errors.len(), 1);
    assert!(
        !res1.errors[0].contains("123456789") && !res1.errors[0].contains('\\'),
        "error label must strip paths and account digits: {}",
        res1.errors[0]
    );

    // Every persisted transaction must be scoped to the authenticated user.
    {
        let stored = harness.txns.txns.lock().unwrap();
        assert_eq!(stored.len(), 2);
        assert!(stored.iter().all(|t| t.user_id == harness.user.id));
    }

    // Re-uploading the exact same statement deduplicates cleanly.
    let ctx2 = make_context(&harness, true).await;
    let res2 = ctx2
        .scope(upload_bank_csv(vec![UploadedCsvFileDto {
            filename: "reupload.csv".to_owned(),
            content: csv.to_owned(),
        }]))
        .await
        .expect("re-upload succeeds");
    assert_eq!(res2.files_processed, 1);
    assert_eq!(res2.imported, 0);
    assert_eq!(res2.skipped_duplicates, 2);
    assert_eq!(res2.skipped_before_cutover, 1);
    assert_eq!(res2.pending_inbox_size, 2);
}
