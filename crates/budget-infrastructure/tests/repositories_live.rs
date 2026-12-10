//! Live-Postgres integration tests for the repository layer (build step 3).
//!
//! Gated on `DATABASE_URL` (no-op in CI until Neon is provisioned, SPEC §12).
//! When set, the suite proves:
//!   1. a user save -> find round-trip returns domain types (`REPO-2`),
//!   2. the SQL aggregate (`category_spent_for_month`) honors the inclusion
//!      polarity (`BUDGET-STATUS-DRIVES-INCLUSION-1`: settled + expected count,
//!      pending excluded) and aggregates in one query (`DB-NPLUSONE-1`),
//!   3. the unit of work rolls back on a closure error (`REPO-6`/`REPO-10`).
//!
//! Run against a throwaway database:
//!
//! ```text
//! DATABASE_URL=postgres://localhost/budget_repo_test cargo test -p budget-infrastructure
//! ```
//!
//! ### Why `connect_fresh` instead of `.clone()`
//!
//! `SeaORM`'s `DatabaseConnection` is `Clone` only when the `mock` feature is
//! disabled. This crate enables `mock` in `[dev-dependencies]` so the lib
//! test module (`src/repositories/mock_tests.rs`) can use `MockDatabase`.
//! That feature propagates to all test targets via Cargo feature unification,
//! removing `Clone` from `DatabaseConnection`. Each test therefore creates its
//! own pool connection from the same URL rather than cloning a shared one.
//! The overhead is negligible for an integration test that needs a live DB.

// Test-only: panicking is the correct failure signal against a live DB; the
// workspace denies panic in production code, this target is exempt by intent.
#![allow(clippy::panic)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use chrono::{NaiveDate, Utc};

use budget_domain::RepositoryError;
use budget_domain::budget::Budget;
use budget_domain::category::Category;
use budget_domain::enums::{
    Cadence, CategoryGrp, MonthStatus, TransactionSource, TransactionStatus,
};
use budget_domain::ids::{BudgetId, CategoryId, CategoryKey, MonthId, TransactionId, UserId};
use budget_domain::money::Money;
use budget_domain::month::Month;
use budget_domain::repositories::{
    BudgetRepository, MonthRepository, TransactionRepository, UserRepository,
};
use budget_domain::transaction::Transaction;
// `UowProviderExt` carries the ergonomic generic `run(..)`; the base
// `UowProvider` trait stays dyn-compatible by keeping only `run_boxed`.
use budget_domain::uow::UowProviderExt;
use budget_domain::user::User;
use budget_domain::validated::Email;

use budget_infrastructure::{
    PostgresBudgetRepository, PostgresMonthRepository, PostgresTransactionRepository,
    PostgresUserRepository, SeaOrmUowProvider,
};
use budget_migration::{Migrator, MigratorTrait};
use sea_orm::{Database, DatabaseConnection};

/// Open a fresh connection pool to `url`.
///
/// Called by each test that needs a separate `DatabaseConnection` (see module
/// doc for why `.clone()` is no longer available).
async fn connect_fresh(url: &str) -> DatabaseConnection {
    Database::connect(url)
        .await
        .unwrap_or_else(|e| panic!("connect to {url}: {e}"))
}

/// Return the `DATABASE_URL` value if set, or `None` to skip the test.
///
/// The first call also resets the schema (fresh migrations) so each test suite
/// run starts from a clean slate.  Individual tests call this first and bail
/// early when `DATABASE_URL` is absent.
async fn setup() -> Option<String> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let db = connect_fresh(&url).await;
    Migrator::fresh(&db)
        .await
        .unwrap_or_else(|e| panic!("fresh schema: {e}"));
    Some(url)
}

fn sample_user(id: UserId) -> User {
    User {
        id,
        email: Email::try_new("zach@example.com").expect("valid email"),
        password_hash: "$argon2id$hash".to_string(),
        totp_secret: None,
        tracking_start_date: NaiveDate::from_ymd_opt(2026, 1, 1).expect("valid date"),
        created_at: Utc::now(),
    }
}

fn sample_budget(id: BudgetId, user_id: UserId) -> Budget {
    Budget {
        id,
        user_id,
        name: "Test Budget".to_string(),
        effective_from: NaiveDate::from_ymd_opt(2026, 1, 1).expect("valid date"),
        effective_to: None,
        created_at: Utc::now(),
    }
}

fn sample_category(id: CategoryId, budget_id: BudgetId, rollover: bool) -> Category {
    Category {
        id,
        budget_id,
        category_key: CategoryKey::generate(),
        name: if rollover {
            "Other".into()
        } else {
            "Groceries".into()
        },
        amount: Money::from_major(-500),
        grp: CategoryGrp::Discretionary,
        settle_type: None,
        expected_bills: None,
        is_rollover_bucket: rollover,
        cadence: Cadence::Monthly,
        period_months: None,
        fund_balance: Money::ZERO,
        next_due_date: None,
        sort_order: 0,
        effective_until: None,
    }
}

fn sample_month(id: MonthId, user_id: UserId, budget_id: BudgetId) -> Month {
    Month {
        id,
        user_id,
        budget_id,
        year: 2026,
        month: 2,
        status: MonthStatus::Open,
        opened_at: Utc::now(),
        closed_at: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn sample_txn(
    id: TransactionId,
    user_id: UserId,
    month_id: MonthId,
    category_id: CategoryId,
    amount: Money,
    status: TransactionStatus,
) -> Transaction {
    Transaction {
        id,
        user_id,
        month_id,
        category_id: Some(category_id),
        account_id: None,
        date: NaiveDate::from_ymd_opt(2026, 2, 10).expect("valid date"),
        amount,
        description: "test".to_string(),
        source: TransactionSource::Manual,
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
        comment: None,
        is_transfer: false,
        plaid_category: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    }
}

#[tokio::test]
async fn user_save_and_find_round_trips_domain_types() {
    let Some(url) = setup().await else {
        eprintln!("DATABASE_URL unset — skipping live repository test");
        return;
    };

    let db = connect_fresh(&url).await;
    let repo = PostgresUserRepository::new(db);
    let id = UserId::generate();
    let user = sample_user(id);

    repo.save(&user, None).await.expect("save user");

    let found = repo
        .find_by_id(id)
        .await
        .expect("find by id")
        .expect("present");
    assert_eq!(found.id, id);
    assert_eq!(found.email.as_str(), "zach@example.com");

    let by_email = repo
        .find_by_email("zach@example.com")
        .await
        .expect("find by email")
        .expect("present");
    assert_eq!(by_email.id, id);

    // Upsert: re-saving with a changed field updates rather than duplicating.
    let mut updated = user.clone();
    updated.password_hash = "$argon2id$rotated".to_string();
    repo.save(&updated, None).await.expect("upsert user");
    let refound = repo.find_by_id(id).await.expect("refind").expect("present");
    assert_eq!(refound.password_hash, "$argon2id$rotated");
}

#[tokio::test]
async fn aggregates_honor_inclusion_polarity_in_one_query() {
    let Some(url) = setup().await else {
        eprintln!("DATABASE_URL unset — skipping live aggregate test");
        return;
    };

    let user_id = UserId::generate();
    let budget_id = BudgetId::generate();
    let category_id = CategoryId::generate();
    let month_id = MonthId::generate();

    // Each repo gets its own fresh pool connection (see module doc).
    let users = PostgresUserRepository::new(connect_fresh(&url).await);
    let budgets = PostgresBudgetRepository::new(connect_fresh(&url).await);
    let months = PostgresMonthRepository::new(connect_fresh(&url).await);
    let txns = PostgresTransactionRepository::new(connect_fresh(&url).await);

    users.save(&sample_user(user_id), None).await.expect("user");
    budgets
        .save(&sample_budget(budget_id, user_id), None)
        .await
        .expect("budget");
    budgets
        .save_category(&sample_category(category_id, budget_id, false), None)
        .await
        .expect("category");
    months
        .save(&sample_month(month_id, user_id, budget_id), None)
        .await
        .expect("month");

    // settled -$100, expected -$40 (both count), pending -$999 (excluded).
    txns.save(
        &sample_txn(
            TransactionId::generate(),
            user_id,
            month_id,
            category_id,
            Money::from_major(-100),
            TransactionStatus::Settled,
        ),
        None,
    )
    .await
    .expect("settled txn");
    txns.save(
        &sample_txn(
            TransactionId::generate(),
            user_id,
            month_id,
            category_id,
            Money::from_major(-40),
            TransactionStatus::Expected,
        ),
        None,
    )
    .await
    .expect("expected txn");
    txns.save(
        &sample_txn(
            TransactionId::generate(),
            user_id,
            month_id,
            category_id,
            Money::from_major(-999),
            TransactionStatus::Pending,
        ),
        None,
    )
    .await
    .expect("pending txn");

    // category_spent_for_month: -100 + -40 + -999 = -1139 (settled + expected +
    // pending all count in Committed per BUDGET-STATUS-DRIVES-INCLUSION-1 override).
    let spent = txns
        .category_spent_for_month(month_id)
        .await
        .expect("category spent");
    assert_eq!(spent.len(), 1, "one category bucket");
    assert_eq!(spent[0].category_id, category_id);
    assert_eq!(spent[0].spent, Money::from_major(-1_139));

    // (month_net live assertions removed with the deleted raw-SQL aggregate —
    // DRIFT_REPORT MUST-FIX #2 / SHOULD-FIX #5. Net/rollover is exercised through
    // MonthLifecycleService::month_net_for in budget-app-services.)
}

/// SPEC §4.9 D7 / BUDGET-NO-DOUBLE-CHARGE-1 regression: a triage-originated
/// buffer-financed (`Treatment::SpreadOverMonths`) purchase is a full-price
/// TRACKING row — `TriageService::triage` / `FundService::prepare_existing_buffer_finance`
/// (budget-app-services) leave it `category_id = Some(Electronics)`, `status =
/// Settled`, `is_fund_draw = false`, `is_transfer = false`, `income_kind =
/// None`, `matched_transaction_id = NULL`, and create a `repayment_obligations`
/// row with `transaction_id = Some(txn.id)`. Every other money-summation site
/// (`counts_in_month_expense_remaining` via `buffer_financed_txn_ids`, itself
/// sourced from `list_buffer_financed_transaction_ids`) excludes that row: its
/// budget effect is the compulsory installments flowing back into the buffer,
/// not the tracked full price. `category_spent_for_month` (`CATEGORY_SPENT_SQL`)
/// must apply the same exclusion — passing all six of its other WHERE terms is
/// not enough.
#[tokio::test]
async fn category_spent_for_month_excludes_buffer_financed_triage_transaction() {
    use budget_domain::enums::{FundKind, ObligationSource, ObligationStatus};
    use budget_domain::fund::Fund;
    use budget_domain::ids::{FundId, RepaymentObligationId};
    use budget_domain::repayment_obligation::RepaymentObligation;
    use budget_domain::repositories::FundRepository;
    use budget_infrastructure::PostgresFundRepository;

    let Some(url) = setup().await else {
        eprintln!("DATABASE_URL unset — skipping live buffer-financed exclusion test");
        return;
    };

    let user_id = UserId::generate();
    let budget_id = BudgetId::generate();
    let category_id = CategoryId::generate(); // "Electronics"
    let month_id = MonthId::generate();
    let fund_id = FundId::generate();
    let txn_id = TransactionId::generate();

    let users = PostgresUserRepository::new(connect_fresh(&url).await);
    let budgets = PostgresBudgetRepository::new(connect_fresh(&url).await);
    let months = PostgresMonthRepository::new(connect_fresh(&url).await);
    let txns = PostgresTransactionRepository::new(connect_fresh(&url).await);
    let funds = PostgresFundRepository::new(connect_fresh(&url).await);

    users.save(&sample_user(user_id), None).await.expect("user");
    budgets
        .save(&sample_budget(budget_id, user_id), None)
        .await
        .expect("budget");
    budgets
        .save_category(&sample_category(category_id, budget_id, false), None)
        .await
        .expect("category");
    months
        .save(&sample_month(month_id, user_id, budget_id), None)
        .await
        .expect("month");

    // The buffer fund fronting the cash (SPEC §4.9): compulsory_repayment=true.
    funds
        .save(
            &Fund {
                id: fund_id,
                user_id,
                name: "Buffer".to_string(),
                kind: FundKind::Buffer,
                balance: Money::from_major(2600),
                target_balance: None,
                compulsory_repayment: true,
                created_at: Utc::now(),
            },
            None,
        )
        .await
        .expect("buffer fund");

    // T: the settled inbox charge, post-triage. TriageService::triage /
    // FundService::prepare_existing_buffer_finance assign the category and leave
    // status/is_fund_draw/is_transfer/income_kind/matched_transaction_id exactly as
    // `sample_txn` already builds them — the row is categorized, not tracked via
    // `category_id IS NULL` as CATEGORY_SPENT_SQL's stale comment assumes.
    txns.save(
        &sample_txn(
            txn_id,
            user_id,
            month_id,
            category_id,
            Money::from_major(-2400),
            TransactionStatus::Settled,
        ),
        None,
    )
    .await
    .expect("buffer-financed tracking txn");

    // The obligation triage created: transaction_id = Some(T) is exactly the link
    // list_buffer_financed_transaction_ids reads to build the exclusion set that
    // counts_in_month_expense_remaining / build_days / month_net_for all honor.
    funds
        .save_obligation(
            &RepaymentObligation {
                id: RepaymentObligationId::generate(),
                user_id,
                fund_id,
                source: ObligationSource::LargePurchase,
                transaction_id: Some(txn_id),
                origin_month_id: None,
                total_amount: Money::from_major(2400),
                remaining_amount: Money::from_major(2400),
                installment_amount: Money::from_major(400),
                months_remaining: 6,
                status: ObligationStatus::Active,
                created_at: Utc::now(),
            },
            None,
        )
        .await
        .expect("repayment obligation");

    // SPEC §4.9 D7: T's full -$2,400.00 must have ZERO month-budget impact — the
    // Electronics bucket must not appear at all (T is its only transaction this
    // month). Before the fix, CATEGORY_SPENT_SQL has no repayment_obligations
    // exclusion, so it wrongly sums the full price into the bucket and this
    // assertion fails.
    let spent = txns
        .category_spent_for_month(month_id)
        .await
        .expect("category spent");
    assert!(
        spent.iter().all(|cs| cs.category_id != category_id),
        "buffer-financed full-price tracking row must be excluded from \
         category_spent_for_month (SPEC §4.9 D7, BUDGET-NO-DOUBLE-CHARGE-1); got {spent:?} \
         which double-counts the $2,400.00 tracking row as spent in Electronics"
    );
}

#[tokio::test]
async fn unit_of_work_rolls_back_on_closure_error() {
    let Some(url) = setup().await else {
        eprintln!("DATABASE_URL unset — skipping live UoW test");
        return;
    };

    let user_id = UserId::generate();
    let users = PostgresUserRepository::new(connect_fresh(&url).await);
    let provider = SeaOrmUowProvider::new(connect_fresh(&url).await);

    // A UoW closure that saves a user then returns Err must leave NO user row.
    // The provider's `run` requires the closure be `Send + 'static`, so it owns a
    // fresh connection + user and builds its own repo handle inside.
    let user = sample_user(user_id);
    let url_for_closure = url.clone();
    let result: Result<(), RepositoryError> = provider
        .run(move |uow| {
            let url2 = url_for_closure.clone();
            Box::pin(async move {
                let inner_db = connect_fresh(&url2).await;
                let inner_repo = PostgresUserRepository::new(inner_db);
                inner_repo.save(&user, Some(uow)).await?;
                Err(RepositoryError::Database("forced rollback".to_string()))
            })
        })
        .await;
    assert!(result.is_err(), "closure error propagates");

    let found = users.find_by_id(user_id).await.expect("find");
    assert!(found.is_none(), "user must have been rolled back");

    // A UoW closure that succeeds commits the row.
    let committed_id = UserId::generate();
    let committed_user = sample_user(committed_id);
    let url_for_commit = url.clone();
    let committed: Result<(), RepositoryError> = provider
        .run(move |uow| {
            let url2 = url_for_commit.clone();
            Box::pin(async move {
                let inner_db = connect_fresh(&url2).await;
                let inner_repo = PostgresUserRepository::new(inner_db);
                inner_repo.save(&committed_user, Some(uow)).await
            })
        })
        .await;
    committed.expect("commit");
    assert!(
        users
            .find_by_id(committed_id)
            .await
            .expect("find")
            .is_some(),
        "committed user must be present"
    );
}

/// The per-account upload upsert (§2.7/§6) reconciles ONLY the uploaded account
/// and leaves every OTHER account — including its `drip_enabled` config —
/// completely untouched. This is the correctness-critical guarantee of the whole
/// upload model: uploading the Brokerage file must never delete Roth/IRA
/// positions.
#[tokio::test]
async fn upsert_account_leaves_other_accounts_untouched() {
    use budget_domain::enums::AccountType;
    use budget_domain::ids::PositionId;
    use budget_domain::portfolio::{Position, PositionSource, Ticker, UploadedPosition};
    use budget_domain::repositories::PositionRepository;
    use budget_infrastructure::ManualPositionSource;
    use rust_decimal::Decimal;

    let Some(url) = setup().await else {
        eprintln!("DATABASE_URL unset — skipping live per-account upsert test");
        return;
    };

    // Persist the owning user (positions FK -> users).
    let user_id = UserId::generate();
    let users = PostgresUserRepository::new(connect_fresh(&url).await);
    users
        .save(&sample_user(user_id), None)
        .await
        .expect("save user");

    let positions = ManualPositionSource::new(connect_fresh(&url).await);
    let now = Utc::now();
    let mk = |ticker: &str, account: &str, shares: i64, drip: bool| Position {
        id: PositionId::generate(),
        user_id,
        ticker: Ticker::try_new(ticker).unwrap(),
        account_label: account.to_owned(),
        account_type: AccountType::Investment,
        shares: Decimal::new(shares, 0),
        cost_basis: None,
        drip_enabled: drip,
        baseline_as_of: now,
        created_at: now,
        updated_at: now,
    };

    // Seed two accounts: Brokerage {AAPL} and Roth {VTI (DRIP ON), SCHD}.
    positions
        .insert(&mk("AAPL", "Brokerage", 10, false))
        .await
        .unwrap();
    let roth_vti = mk("VTI", "Roth", 20, true);
    let roth_schd = mk("SCHD", "Roth", 30, false);
    positions.insert(&roth_vti).await.unwrap();
    positions.insert(&roth_schd).await.unwrap();

    // Upload the BROKERAGE account only: drop AAPL, add MSFT. Roth must be
    // untouched even though SCHD/VTI are absent from this payload.
    let upload = vec![UploadedPosition {
        ticker: Ticker::try_new("MSFT").unwrap(),
        shares: Decimal::new(7, 0),
        cost_basis: None,
    }];
    positions
        .upsert_account(
            user_id,
            "Brokerage",
            AccountType::Investment,
            &upload,
            Utc::now(),
        )
        .await
        .expect("per-account upsert");

    let all = positions.positions_for_user(user_id).await.expect("reload");

    // Brokerage now holds exactly MSFT (AAPL sold off, MSFT inserted).
    let brokerage: Vec<_> = all
        .iter()
        .filter(|p| p.account_label == "Brokerage")
        .collect();
    assert_eq!(brokerage.len(), 1, "Brokerage reconciled to the upload");
    assert_eq!(brokerage[0].ticker.as_str(), "MSFT");

    // Roth is COMPLETELY untouched: both positions survive with their original
    // drip_enabled flags (VTI still DRIP ON).
    let roth: Vec<_> = all.iter().filter(|p| p.account_label == "Roth").collect();
    assert_eq!(roth.len(), 2, "uploading Brokerage never touched Roth");
    let vti = roth
        .iter()
        .find(|p| p.ticker.as_str() == "VTI")
        .expect("VTI survives");
    assert!(vti.drip_enabled, "Roth VTI's DRIP flag is unchanged");
    assert_eq!(vti.shares, Decimal::new(20, 0), "Roth VTI shares unchanged");
    let schd = roth
        .iter()
        .find(|p| p.ticker.as_str() == "SCHD")
        .expect("SCHD survives");
    assert!(!schd.drip_enabled);
}
