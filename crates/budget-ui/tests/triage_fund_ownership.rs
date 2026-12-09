//! Regression test: `triage_transaction` must verify the wire-supplied
//! `fund_id` belongs to the authenticated caller, not just the transaction
//! (`BUDGET-AUTH-GATE-1`, `SPEC §9.1`).
//!
//! Server-only (`#[cfg(feature = "server")]`), matching `tests/auth_gate.rs`'s
//! established pattern: drive the REAL server function
//! (`budget_ui::services::triage::triage_transaction`) inside a
//! `FullstackContext` scope with an in-memory session + DB-free fakes, so no
//! Postgres is needed. The fakes mirror the in-memory style established in
//! `budget-app-services/src/triage/tests.rs` (Mutex-backed stores, an
//! independent `rust_decimal` oracle for the money assertion, `Money::from_major`
//! fixtures) since those fakes are not exported from that crate.
//!
//! Scenario (the proven failure): User A owns FUND-A (a buffer,
//! balance = $5,000.00, `compulsory_repayment = true`). User B is authenticated
//! and triages their OWN settled, uncategorized -$120.00 transaction with
//! `PayFromSavings { fund_id: FUND-A }`. Before the fix, the `owned` check only
//! verifies the TRANSACTION belongs to B — it never checks the fund — so
//! `TriageService::triage` -> `FundService::prepare_existing_fund_draw` loads
//! FUND-A by bare id (no user filter) and silently debits it to $4,880.00. The
//! fix must reject the call (fund not owned by the caller) and leave FUND-A
//! untouched at $5,000.00.
#![cfg(feature = "server")]
#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]
#![allow(clippy::panic)]
#![allow(clippy::similar_names)] // user_a_id / user_b_id / fund_a_id are deliberately parallel

use std::any::Any;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Utc;
use dioxus::fullstack::FullstackContext;
use http::Request;
use rust_decimal::Decimal;
use tower_sessions::{MemoryStore, Session};

use budget_domain::RepositoryError;
use budget_domain::auth::WebauthnCredential;
use budget_domain::auth::WebauthnCredentialRepository;
use budget_domain::budget::Budget;
use budget_domain::category::Category;
use budget_domain::enums::{FundKind, TransactionSource, TransactionStatus};
use budget_domain::fund::Fund;
use budget_domain::ids::{
    BudgetId, CategoryId, FundId, MonthId, RepaymentObligationId, TransactionId, UserId,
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

use budget_app_services::{AuthService, CarryoverService, FundService, TriageService};
use budget_infrastructure::WebauthnService;
use budget_infrastructure::auth::{Argon2idHasher, Rfc6238TotpService};
use budget_ui::server_state::{AppState, TriageState};
use budget_ui::services::gate::SESSION_USER_ID_KEY;
use budget_ui::services::triage::{TreatmentDto, TriageRequestDto, triage_transaction};

// ---------------------------------------------------------------------------
// Fakes (DB-free, in-memory — mirrors budget-app-services/src/triage/tests.rs)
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
}

#[async_trait]
impl TransactionRepository for FakeTransactionRepo {
    async fn find_by_id(&self, id: TransactionId) -> Result<Option<Transaction>, RepositoryError> {
        let store = self.store.lock().map_err(poisoned)?;
        Ok(store.txns.iter().find(|t| t.id == id).cloned())
    }
    async fn list_for_month(
        &self,
        _month_id: MonthId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        Ok(Vec::new())
    }
    async fn list_pending_inbox(
        &self,
        user_id: UserId,
    ) -> Result<Vec<Transaction>, RepositoryError> {
        // Mirrors the real inbox predicate (SPEC §7): settled + uncategorized +
        // not a transfer + not income + this user.
        let store = self.store.lock().map_err(poisoned)?;
        let mut rows: Vec<Transaction> = store
            .txns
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
        _month_id: MonthId,
    ) -> Result<Option<Transaction>, RepositoryError> {
        Ok(None)
    }
    async fn find_by_plaid_transaction_id(
        &self,
        _plaid_transaction_id: &str,
    ) -> Result<Option<Transaction>, RepositoryError> {
        Ok(None)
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

// Unused by triage directly, but `FundService::new` requires one.
/// No months: this test never reaches the carryover step (it fails on fund
/// ownership first), so every lookup is empty.
struct NoMonths;

#[async_trait]
impl MonthRepository for NoMonths {
    async fn find_by_id(&self, _id: MonthId) -> Result<Option<Month>, RepositoryError> {
        Ok(None)
    }
    async fn find_by_year_month(
        &self,
        _user_id: UserId,
        _year: i32,
        _month: i32,
    ) -> Result<Option<Month>, RepositoryError> {
        Ok(None)
    }
    async fn find_latest(&self, _user_id: UserId) -> Result<Option<Month>, RepositoryError> {
        Ok(None)
    }
    async fn list_for_user(&self, _user_id: UserId) -> Result<Vec<Month>, RepositoryError> {
        Ok(Vec::new())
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

struct FakeBudgetRepo;

#[async_trait]
impl BudgetRepository for FakeBudgetRepo {
    async fn find_by_id(&self, _id: BudgetId) -> Result<Option<Budget>, RepositoryError> {
        Ok(None)
    }
    async fn find_active_for_date(
        &self,
        _user_id: UserId,
        _date: chrono::NaiveDate,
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

/// A single-user repository, exactly like `auth_gate.rs`'s `FakeUserRepo`:
/// returns the held user only on an id match.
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

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn user_with_id(id: UserId, email: &str) -> User {
    User {
        id,
        email: Email::try_new(email).expect("email"),
        password_hash: "$argon2id$x".to_owned(),
        totp_secret: None,
        tracking_start_date: chrono::NaiveDate::from_ymd_opt(2026, 7, 1).expect("date"),
        created_at: Utc::now(),
    }
}

/// FUND-A: User A's buffer, balance $5,000.00, compulsory repayment.
fn buffer_fund(user_id: UserId, balance: Money) -> Fund {
    Fund {
        id: FundId::generate(),
        user_id,
        name: "Emergency Buffer".to_owned(),
        kind: FundKind::Buffer,
        balance,
        target_balance: Some(Money::from_major(5_000)),
        compulsory_repayment: true,
        created_at: Utc::now(),
    }
}

/// TXN-B: a settled, uncategorized -$120.00 inbox row owned by User B.
fn settled_uncategorized(user_id: UserId, amount: Money) -> Transaction {
    let now = Utc::now();
    Transaction {
        id: TransactionId::generate(),
        user_id,
        month_id: MonthId::generate(),
        category_id: None,
        account_id: None,
        date: chrono::NaiveDate::from_ymd_opt(2026, 9, 1).unwrap_or(chrono::NaiveDate::MIN),
        amount,
        description: "COFFEE SHOP".to_owned(),
        source: TransactionSource::Plaid,
        plaid_transaction_id: Some("plaid-b-1".to_owned()),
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

fn app_state(users: Arc<dyn UserRepository>) -> AppState {
    let credentials = Arc::new(NoopCredentials);
    let passwords = Arc::new(Argon2idHasher::new());
    let totp = Arc::new(Rfc6238TotpService::new());
    let auth = Arc::new(AuthService::new(
        users.clone(),
        credentials,
        passwords,
        totp,
    ));
    let webauthn = Arc::new(
        WebauthnService::new("localhost", "http://localhost:8080", "Budget Tracker")
            .expect("valid rp params build the webauthn engine"),
    );
    AppState::new(users, auth, webauthn)
}

/// Build a request carrying `AppState`, `TriageState`, and a `Session` extension,
/// then run `triage_transaction` inside the matching `FullstackContext` scope —
/// exactly the plumbing a real server-function call runs in (mirrors
/// `tests/auth_gate.rs`'s `run_gate_with`).
async fn run_triage_with(
    app: AppState,
    triage_state: TriageState,
    session: Session,
    request: TriageRequestDto,
) -> Result<budget_ui::services::triage::TriageResultDto, dioxus::prelude::ServerFnError> {
    let mut http_request = Request::builder()
        .method("POST")
        .uri("/api/triage_transaction")
        .body(())
        .unwrap();
    http_request.extensions_mut().insert(app);
    http_request.extensions_mut().insert(triage_state);
    http_request.extensions_mut().insert(session);
    let (parts, ()) = http_request.into_parts();

    FullstackContext::new(parts)
        .scope(async move { triage_transaction(request).await })
        .await
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn triage_transaction_rejects_a_fund_id_not_owned_by_the_caller() {
    // User A owns FUND-A: a buffer, balance $5,000.00, compulsory_repayment=true.
    let user_a_id = UserId::generate();
    let fund_a = buffer_fund(user_a_id, Money::from_major(5_000));
    let fund_a_id = fund_a.id;

    // User B is authenticated and owns their own settled, uncategorized -$120.00
    // transaction (TXN-B).
    let user_b = user_with_id(UserId::generate(), "userb@example.com");
    let user_b_id = user_b.id;
    let txn_b = settled_uncategorized(user_b_id, Money::from_minor(-12_000)); // -$120.00
    let txn_b_id = txn_b.id;
    let category_b = CategoryId::generate();

    // Wire the real TriageService/FundService over the in-memory fakes.
    let funds_repo = Arc::new(FakeFundRepo::new());
    funds_repo.store.lock().unwrap().funds.push(fund_a);
    let transactions_repo = Arc::new(FakeTransactionRepo::new());
    transactions_repo.insert(txn_b);
    let budgets_repo = Arc::new(FakeBudgetRepo);

    let fund_service = Arc::new(FundService::new(
        Arc::clone(&funds_repo) as Arc<dyn FundRepository>,
        Arc::clone(&transactions_repo) as Arc<dyn TransactionRepository>,
        budgets_repo as Arc<dyn BudgetRepository>,
        Arc::new(FakeUowProvider) as Arc<dyn UowProvider>,
    ));
    let carryover = Arc::new(CarryoverService::new(
        Arc::new(NoMonths) as Arc<dyn MonthRepository>,
        Arc::clone(&transactions_repo) as Arc<dyn TransactionRepository>,
        Arc::new(FakeBudgetRepo) as Arc<dyn BudgetRepository>,
    ));
    let triage_service = Arc::new(TriageService::new(
        Arc::clone(&transactions_repo) as Arc<dyn TransactionRepository>,
        Arc::clone(&fund_service),
        Arc::new(FakeUowProvider) as Arc<dyn UowProvider>,
        carryover,
    ));
    let triage_state = TriageState::new(triage_service, None);

    let app = app_state(Arc::new(FakeUserRepo { user: user_b }));

    // Authenticate as User B (the login-written session key).
    let store = Arc::new(MemoryStore::default());
    let session = Session::new(None, store.clone(), None);
    session
        .insert(SESSION_USER_ID_KEY, user_b_id)
        .await
        .unwrap();

    // User B calls triage_transaction on THEIR OWN transaction, but names User
    // A's FUND-A as the PayFromSavings target — the cross-user attack.
    let request = TriageRequestDto {
        transaction_id: txn_b_id.to_string(),
        category_id: Some(category_b.to_string()),
        comment: None,
        treatment: TreatmentDto::PayFromSavings {
            fund_id: fund_a_id.to_string(),
        },
        settles_pending_id: None,
    };

    let result = run_triage_with(app, triage_state, session, request).await;

    // The call must be REJECTED — a fund not owned by the caller must never be
    // reachable via a wire-supplied id, no matter whose transaction it rides in
    // on.
    let err = result
        .expect_err("triage_transaction must reject a fund_id that does not belong to the caller");
    let dioxus::prelude::ServerFnError::ServerError { code, .. } = err else {
        panic!("expected an opaque ServerError, got {err:?}");
    };
    assert_eq!(
        code, 400,
        "a fund owned by a different user must be rejected as a bad request, not silently applied"
    );

    // FUND-A must be untouched at $5,000.00 — an independent `rust_decimal`
    // oracle re-derives the expected balance so this cannot tautologically pass
    // against the build's own (buggy) arithmetic.
    let fund_a_after = funds_repo.fund(fund_a_id);
    let oracle_balance = Decimal::from(5_000);
    assert_eq!(
        fund_a_after.balance.as_decimal(),
        oracle_balance,
        "FUND-A must stay at exactly $5,000.00 — User B's charge must never debit it"
    );
    assert_eq!(fund_a_after.balance, Money::from_major(5_000));
}
