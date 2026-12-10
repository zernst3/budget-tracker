//! Input gathering for the projections (`ORCH-NEW-PATH-TESTS-1`): which
//! values count, how they link to profiles, where savings come from, and an
//! empty profile projecting nothing. The arithmetic is tested in the domain.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{NaiveDate, TimeZone, Utc};
use rust_decimal::Decimal;

use budget_domain::account_snapshot::{
    AccountSnapshotRepository, AccountValueBasis, AccountValueSnapshot,
};
use budget_domain::enums::{IncomeKind, MonthStatus, TransactionSource, TransactionStatus};
use budget_domain::error::RepositoryError;
use budget_domain::ids::{
    AccountValueSnapshotId, BudgetId, CategoryId, InvestmentAccountProfileId, MonthId,
    TransactionId, UserId,
};
use budget_domain::money::Money;
use budget_domain::month::Month;
use budget_domain::retirement::{
    InvestmentAccountKind, InvestmentAccountProfile, OptionalRange, RetirementGoals,
};
use budget_domain::retirement_projection::{
    Access, Figure, MonthlySavings, ProjectionInput, UnknownBecause,
};
use budget_domain::transaction::Transaction;

use super::{LedgerRepos, retirement_projection};
use crate::deficit_financing::tests::{
    FakeFundRepo, FakeMonthRepo, FakeTransactionRepo, FundStore, MonthStore, TxnStore,
};
use crate::retirement::RetirementGoalsService;
use crate::retirement::tests::{
    FakeAccounts, FakeGoals, FakePositions, FakeProfiles, account, position,
};

/// Snapshots served through the trait's DEFAULT `latest_day` (it reads
/// `list_since`), so the default is exercised too.
struct FakeSnapshots(Vec<AccountValueSnapshot>);

#[async_trait]
impl AccountSnapshotRepository for FakeSnapshots {
    async fn insert_missing(&self, _s: &[AccountValueSnapshot]) -> Result<u64, RepositoryError> {
        Ok(0)
    }
    async fn any_on(&self, _u: UserId, _d: NaiveDate) -> Result<bool, RepositoryError> {
        Ok(false)
    }
    async fn list_since(
        &self,
        u: UserId,
        since: NaiveDate,
    ) -> Result<Vec<AccountValueSnapshot>, RepositoryError> {
        Ok(self
            .0
            .iter()
            .filter(|s| s.user_id == u && s.snapshot_date >= since)
            .cloned()
            .collect())
    }
}

fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

fn snap(user_id: UserId, label: &str, date: NaiveDate, dollars: i64) -> AccountValueSnapshot {
    AccountValueSnapshot {
        id: AccountValueSnapshotId::generate(),
        user_id,
        account_id: None,
        account_label: label.to_owned(),
        snapshot_date: date,
        value: Money::from_major(dollars),
        value_basis: AccountValueBasis::Reported,
        captured_at: Utc::now(),
    }
}

fn txn(user_id: UserId, month_id: MonthId, dollars: i64, income: bool) -> Transaction {
    let now = Utc::now();
    Transaction {
        id: TransactionId::generate(),
        user_id,
        month_id,
        category_id: (!income).then(CategoryId::generate),
        account_id: None,
        date: day(2026, 11, 5),
        amount: Money::from_major(dollars),
        description: "row".to_owned(),
        source: TransactionSource::Manual,
        plaid_transaction_id: None,
        status: TransactionStatus::Settled,
        income_kind: income.then_some(IncomeKind::Budgeted),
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
        created_at: now,
        updated_at: now,
    }
}

struct World {
    user: UserId,
    goals: RetirementGoalsService,
    snapshots: FakeSnapshots,
    months: FakeMonthRepo,
    transactions: FakeTransactionRepo,
    funds: FakeFundRepo,
}

const BROKERAGE: &str = "Example Brokerage ••••1234";
const WORKPLACE: &str = "Workplace Plan";

/// A made-up user: a brokerage with an account row and a taxable profile, a
/// workplace plan known only by its holdings' label, a reserved cash label,
/// and one November ledger month with $6,000 income and $3,500 spending.
fn world(goals: Option<RetirementGoals>) -> World {
    let user = UserId::generate();
    let brokerage = account(user, "Brokerage", "Example Brokerage", "1234");
    let now = Utc::now();
    let profile = InvestmentAccountProfile {
        id: InvestmentAccountProfileId::generate(),
        user_id: user,
        account_id: brokerage.id,
        kind: Some(InvestmentAccountKind::Taxable),
        access_age: None,
        rule_of_55_eligible: None,
        notes: None,
        created_at: now,
        updated_at: now,
    };
    let service = RetirementGoalsService::new(
        Arc::new(FakeGoals(Mutex::new(goals))),
        Arc::new(FakeProfiles(Mutex::new(vec![profile]))),
        Arc::new(FakeAccounts(vec![brokerage])),
        Arc::new(FakePositions(vec![
            position(user, BROKERAGE, "VTI"),
            position(user, WORKPLACE, "SPY"),
        ])),
    );
    let older = day(2026, 12, 1);
    let latest = day(2026, 12, 9);
    let snapshots = FakeSnapshots(vec![
        snap(user, BROKERAGE, older, 1_000),
        snap(user, "Closed account", older, 99_000),
        snap(user, BROKERAGE, latest, 60_000),
        snap(user, WORKPLACE, latest, 40_000),
        snap(user, "Emergency cash", latest, 15_000),
    ]);
    let nov = Month {
        id: MonthId::generate(),
        user_id: user,
        budget_id: BudgetId::generate(),
        year: 2026,
        month: 11,
        status: MonthStatus::Closed,
        opened_at: now,
        closed_at: None,
    };
    let txns = vec![
        txn(user, nov.id, 6_000, true),
        txn(user, nov.id, -3_500, false),
    ];
    World {
        user,
        goals: service,
        snapshots,
        months: FakeMonthRepo {
            store: Mutex::new(MonthStore { months: vec![nov] }),
        },
        transactions: FakeTransactionRepo {
            store: Mutex::new(TxnStore { txns }),
        },
        funds: FakeFundRepo {
            store: Mutex::new(FundStore::default()),
        },
    }
}

async fn run(w: &World) -> super::RetirementProjectionReport {
    let now = Utc.with_ymd_and_hms(2026, 12, 10, 15, 0, 0).unwrap();
    retirement_projection(
        &w.goals,
        &w.snapshots,
        LedgerRepos {
            months: &w.months,
            transactions: &w.transactions,
            funds: &w.funds,
        },
        w.user,
        now,
    )
    .await
    .unwrap()
}

fn goals() -> RetirementGoals {
    let mut g = RetirementGoals::empty(UserId::generate(), Utc::now());
    g.birth_year = Some(1986);
    g.retirement_age = OptionalRange::new(Some(50), Some(55));
    g.nominal_return_pct = OptionalRange::new(Some(Decimal::new(5, 0)), Some(Decimal::new(7, 0)));
    g
}

#[tokio::test]
async fn uses_the_latest_day_of_investment_accounts_and_the_ledger_savings() {
    let w = world(Some(goals()));
    let report = run(&w).await;
    let p = &report.projection;

    // Latest day only, investment labels only: 60,000 + 40,000. The cash
    // label is left out and listed; the older day's rows are ignored.
    assert_eq!(p.current_balance, Figure::Value(Money::from_major(100_000)));
    assert_eq!(p.balances_as_of, Some(day(2026, 12, 9)));
    assert_eq!(report.not_investment_accounts, vec!["Emergency cash"]);
    assert!(report.accounts_without_value.is_empty());

    // Savings: 6,000 income − 3,500 spending over one ledger month.
    assert_eq!(
        p.monthly_savings,
        Figure::Value(MonthlySavings {
            amount: Money::from_major(2_500),
            months_observed: 1,
        })
    );
    // Balance and savings were found, so neither is missing.
    assert!(!p.missing.contains(&ProjectionInput::InvestmentBalances));
    assert!(!p.missing.contains(&ProjectionInput::MonthlySavings));
    let balance_50 = p.ages[0].projection.value().unwrap().scenarios[0]
        .balance
        .value()
        .copied();
    assert!(balance_50.is_some_and(|b| b > Money::from_major(100_000)));
}

#[tokio::test]
async fn links_values_to_profiles_and_never_assumes_access() {
    let w = world(Some(goals()));
    let report = run(&w).await;
    let age = report.projection.ages[0].projection.value().unwrap();
    let by_label = |label: &str| age.access.iter().find(|a| a.label == label).unwrap();
    assert_eq!(
        by_label(BROKERAGE).kind,
        Some(InvestmentAccountKind::Taxable)
    );
    // The workplace plan has no account record: unknown access, not assumed.
    assert_eq!(
        by_label(WORKPLACE).access,
        Access::Unknown(UnknownBecause::NoAccountRecord)
    );
}

#[tokio::test]
async fn no_saved_goals_project_nothing() {
    let w = world(None);
    let report = run(&w).await;
    let p = &report.projection;
    for input in [
        ProjectionInput::BirthYear,
        ProjectionInput::RetirementAgeLow,
        ProjectionInput::NominalReturnLow,
        ProjectionInput::WithdrawalRateLow,
        ProjectionInput::Inflation,
    ] {
        assert!(p.missing.contains(&input), "{input:?}");
    }
    assert!(p.ages.iter().all(|a| a.projection.value().is_none()));
    // The balance and savings are still found and shown.
    assert!(p.current_balance.value().is_some());
    assert!(p.monthly_savings.value().is_some());
}

#[test]
fn an_account_with_no_value_is_listed_and_a_snapshot_links_by_account_id() {
    use crate::retirement::InvestmentAccountRow;

    let user = UserId::generate();
    let acct = account(user, "Renamed brokerage", "Example", "9999");
    let rows = vec![
        InvestmentAccountRow {
            label: "Renamed brokerage".to_owned(),
            account: Some(acct.clone()),
            profile: None,
            holdings: 0,
        },
        InvestmentAccountRow {
            label: "Never priced".to_owned(),
            account: None,
            profile: None,
            holdings: 1,
        },
    ];
    let mut s = snap(user, "Old label ••••9999", day(2026, 12, 9), 5_000);
    s.account_id = Some(acct.id);
    let report = super::build_report(
        RetirementGoals::empty(user, Utc::now()),
        &rows,
        &[s],
        None,
        day(2026, 12, 10),
    );
    assert_eq!(report.accounts_without_value, vec!["Never priced"]);
    assert!(report.not_investment_accounts.is_empty());
    assert_eq!(
        report.projection.current_balance,
        Figure::Value(Money::from_major(5_000))
    );
    assert_eq!(
        report.projection.monthly_savings.missing(),
        &[ProjectionInput::MonthlySavings]
    );
}
