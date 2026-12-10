//! The once-a-day snapshot recorder (`ORCH-NEW-PATH-TESTS-1`): the in-memory
//! guard, the database probe after a restart, and the label → account link.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{NaiveDate, TimeZone, Utc};

use budget_domain::account_snapshot::{AccountSnapshotRepository, AccountValueSnapshot};
use budget_domain::error::RepositoryError;
use budget_domain::ids::UserId;
use budget_domain::money::Money;
use budget_domain::portfolio::{CashBalance, NetWorth, PortfolioSnapshot};

use super::{AccountSnapshotService, SnapshotOutcome, home_date};
use crate::retirement::tests::{FakeAccounts, account};

#[derive(Default)]
struct FakeSnapshots {
    rows: Mutex<Vec<AccountValueSnapshot>>,
    probes: Mutex<u32>,
}

#[async_trait]
impl AccountSnapshotRepository for FakeSnapshots {
    async fn insert_missing(&self, s: &[AccountValueSnapshot]) -> Result<u64, RepositoryError> {
        let mut rows = self.rows.lock().unwrap();
        let mut n = 0;
        for x in s {
            if !rows.iter().any(|r| {
                r.user_id == x.user_id
                    && r.account_label == x.account_label
                    && r.snapshot_date == x.snapshot_date
            }) {
                rows.push(x.clone());
                n += 1;
            }
        }
        Ok(n)
    }
    async fn any_on(&self, u: UserId, d: NaiveDate) -> Result<bool, RepositoryError> {
        *self.probes.lock().unwrap() += 1;
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.user_id == u && r.snapshot_date == d))
    }
    async fn list_since(
        &self,
        _u: UserId,
        _d: NaiveDate,
    ) -> Result<Vec<AccountValueSnapshot>, RepositoryError> {
        Ok(self.rows.lock().unwrap().clone())
    }
}

fn snapshot(user_id: UserId, captured_at: chrono::DateTime<Utc>) -> PortfolioSnapshot {
    PortfolioSnapshot {
        user_id,
        positions: vec![],
        cash_balances: vec![
            CashBalance {
                account_label: "Example Brokerage ••••1234".to_owned(),
                balance: Money::from_minor(10_000),
                reserved: false,
            },
            CashBalance {
                account_label: "No record".to_owned(),
                balance: Money::from_minor(500),
                reserved: true,
            },
        ],
        buffer_total: Money::ZERO,
        net_worth: NetWorth {
            total_cash: Money::ZERO,
            total_positions: Money::ZERO,
            liabilities: Money::ZERO,
            total: Money::ZERO,
        },
        total_invested: Money::ZERO,
        captured_at,
        news: vec![],
        market_news: vec![],
        goals: None,
        review_kind: budget_domain::portfolio::ReviewKind::Recommendations,
    }
}

#[test]
fn the_day_is_the_home_timezone_day() {
    // 03:00 UTC on the 11th is still the 10th in New York.
    let t = Utc.with_ymd_and_hms(2026, 12, 11, 3, 0, 0).unwrap();
    assert_eq!(home_date(t), NaiveDate::from_ymd_opt(2026, 12, 10).unwrap());
}

#[tokio::test]
async fn one_write_per_day_then_no_database_work() {
    let user = UserId::generate();
    let a = account(
        user,
        "Example Brokerage ••••1234",
        "Example Brokerage",
        "1234",
    );
    let repo = Arc::new(FakeSnapshots::default());
    let svc = AccountSnapshotService::new(
        Arc::clone(&repo) as Arc<dyn AccountSnapshotRepository>,
        Arc::new(FakeAccounts(vec![a.clone()])),
    );
    let t = Utc.with_ymd_and_hms(2026, 12, 10, 15, 0, 0).unwrap();

    assert_eq!(
        svc.record_daily(&snapshot(user, t)).await.unwrap(),
        SnapshotOutcome::Inserted(2)
    );
    let rows = repo.rows.lock().unwrap().clone();
    let linked = rows
        .iter()
        .find(|r| r.account_label.starts_with("Example"))
        .unwrap();
    assert_eq!(
        linked.account_id,
        Some(a.id),
        "the label resolves to its account"
    );
    assert!(
        rows.iter()
            .any(|r| r.account_label == "No record" && r.account_id.is_none())
    );

    // Later the same day: the in-memory guard answers, no probe.
    let probes = *repo.probes.lock().unwrap();
    assert_eq!(
        svc.record_daily(&snapshot(user, t + chrono::Duration::hours(2)))
            .await
            .unwrap(),
        SnapshotOutcome::AlreadyRecordedInMemory
    );
    assert_eq!(*repo.probes.lock().unwrap(), probes);

    // The next day writes again.
    assert_eq!(
        svc.record_daily(&snapshot(user, t + chrono::Duration::days(1)))
            .await
            .unwrap(),
        SnapshotOutcome::Inserted(2)
    );
}

#[tokio::test]
async fn after_a_restart_the_database_probe_stops_a_second_write() {
    let user = UserId::generate();
    let repo = Arc::new(FakeSnapshots::default());
    let t = Utc.with_ymd_and_hms(2026, 12, 10, 15, 0, 0).unwrap();
    let first = AccountSnapshotService::new(
        Arc::clone(&repo) as Arc<dyn AccountSnapshotRepository>,
        Arc::new(FakeAccounts::default()),
    );
    first.record_daily(&snapshot(user, t)).await.unwrap();

    // A new process: empty guard, same database.
    let restarted = AccountSnapshotService::new(
        Arc::clone(&repo) as Arc<dyn AccountSnapshotRepository>,
        Arc::new(FakeAccounts::default()),
    );
    assert_eq!(
        restarted.record_daily(&snapshot(user, t)).await.unwrap(),
        SnapshotOutcome::AlreadyStored
    );
    assert_eq!(repo.rows.lock().unwrap().len(), 2);
}
