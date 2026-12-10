//! Trailing 12-month ledger cash flow for the review input
//! (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §4, stage 2).
//!
//! Loads the ledger months inside the window and their transactions in two
//! reads (months plus the buffer-financed ids in parallel, then every
//! window month's rows in one `IN` query) and hands them to the pure
//! [`trailing_cash_flow`], where the rules live (income only once posted).

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Utc};

use budget_domain::trailing_cash_flow::{
    LedgerCashFlow, LedgerMonth, YearMonth, trailing_cash_flow, trailing_window,
};
use budget_domain::ids::{MonthId, TransactionId, UserId};
use budget_domain::repositories::{FundRepository, MonthRepository, TransactionRepository};

use crate::account_snapshots::home_date;
use crate::error::ServiceError;

/// The user's cash flow over the 12 complete months before `now`'s month
/// (home timezone).
///
/// # Errors
/// [`ServiceError`] on a persistence failure.
pub async fn trailing_ledger_cash_flow(
    months: &dyn MonthRepository,
    transactions: &dyn TransactionRepository,
    funds: &dyn FundRepository,
    user_id: UserId,
    now: DateTime<Utc>,
) -> Result<LedgerCashFlow, ServiceError> {
    let window = trailing_window(YearMonth::of(home_date(now)));
    // Independent reads (ARCH-PARALLEL-INDEPENDENT-1).
    let (all_months, financed) = futures::try_join!(
        months.list_for_user(user_id),
        funds.list_buffer_financed_transaction_ids(user_id),
    )?;

    let in_window: HashMap<MonthId, YearMonth> = all_months
        .iter()
        .filter_map(|m| {
            let ym = YearMonth {
                year: m.year,
                month: u32::try_from(m.month).ok()?,
            };
            window.contains(ym).then_some((m.id, ym))
        })
        .collect();
    let ids: Vec<MonthId> = in_window.keys().copied().collect();
    // One query for every month in the window (SQL-DB-NPLUSONE-1).
    let rows = transactions.list_for_months(&ids).await?;

    let mut by_month: HashMap<MonthId, LedgerMonth> = in_window
        .iter()
        .map(|(id, ym)| {
            (
                *id,
                LedgerMonth {
                    month: *ym,
                    transactions: Vec::new(),
                },
            )
        })
        .collect();
    for t in rows {
        if let Some(lm) = by_month.get_mut(&t.month_id) {
            lm.transactions.push(t);
        }
    }
    let ledger: Vec<LedgerMonth> = by_month.into_values().collect();
    let financed: BTreeSet<TransactionId> = financed.into_iter().collect();
    Ok(trailing_cash_flow(&ledger, window, &financed))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::sync::Mutex;

    use chrono::{NaiveDate, TimeZone, Utc};

    use budget_domain::enums::{IncomeKind, MonthStatus, TransactionSource, TransactionStatus};
    use budget_domain::ids::{BudgetId, CategoryId, MonthId, TransactionId, UserId};
    use budget_domain::money::Money;
    use budget_domain::month::Month;
    use budget_domain::transaction::Transaction;

    use super::trailing_ledger_cash_flow;
    use crate::deficit_financing::tests::{
        FakeFundRepo, FakeMonthRepo, FakeTransactionRepo, FundStore, MonthStore, TxnStore,
    };

    fn month(user_id: UserId, year: i32, m: i32) -> Month {
        Month {
            id: MonthId::generate(),
            user_id,
            budget_id: BudgetId::generate(),
            year,
            month: m,
            status: MonthStatus::Closed,
            opened_at: Utc::now(),
            closed_at: None,
        }
    }

    fn txn(user_id: UserId, month_id: MonthId, cents: i64, income: bool) -> Transaction {
        let now = Utc::now();
        Transaction {
            id: TransactionId::generate(),
            user_id,
            month_id,
            category_id: (!income).then(CategoryId::generate),
            account_id: None,
            date: NaiveDate::from_ymd_opt(2026, 6, 1).unwrap(),
            amount: Money::from_minor(cents),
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

    #[tokio::test]
    async fn reads_only_the_window_months_and_groups_rows_by_month() {
        let user = UserId::generate();
        let nov = month(user, 2026, 11);
        let oct = month(user, 2026, 10);
        let current = month(user, 2026, 12);
        let too_old = month(user, 2025, 11);
        let txns = vec![
            txn(user, nov.id, 600_000, true),
            txn(user, nov.id, -300_000, false),
            txn(user, oct.id, 600_000, true),
            txn(user, oct.id, -500_000, false),
            txn(user, current.id, 900_000, true),
            txn(user, too_old.id, -900_000, false),
        ];
        let months = FakeMonthRepo {
            store: Mutex::new(MonthStore {
                months: vec![nov, oct, current, too_old],
            }),
        };
        let transactions = FakeTransactionRepo {
            store: Mutex::new(TxnStore { txns }),
        };
        let funds = FakeFundRepo {
            store: Mutex::new(FundStore::default()),
        };

        let now = Utc.with_ymd_and_hms(2026, 12, 10, 15, 0, 0).unwrap();
        let cf = trailing_ledger_cash_flow(&months, &transactions, &funds, user, now)
            .await
            .unwrap();
        assert_eq!(cf.months_observed, 2, "October and November only");
        assert_eq!(cf.avg_monthly_income, Some(Money::from_minor(600_000)));
        assert_eq!(cf.avg_monthly_spending, Some(Money::from_minor(400_000)));
        // (12000 - 8000) / 12000 = 0.3333.
        assert_eq!(cf.savings_rate, Some(rust_decimal::Decimal::new(3333, 4)));
    }
}
