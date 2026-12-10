//! Idempotent CLI importer for closed historical spreadsheet months
//! (`BUDGET-CUTOVER-1` historical backfill carve-out, `ORCH-CONTEXT-OVERRIDE-1`).
//!
//! Usage:
//!   `DATABASE_URL=... cargo run -p budget-ui --bin backfill-historical -- --email zach@local.dev --year 2026 --dir ./backfill/2026`
//!
//! Expects TSV files named `01.tsv` .. `11.tsv` (zero-padded month number) in `--dir`.
//! Safety invariants:
//! - Strictly refuses any month `>= users.tracking_start_date` (never touches live months).
//! - Idempotent: skips any `(user_id, year, month)` that already exists in `months`.
//! - Writes historical months with `status = closed` and never modifies `tracking_start_date`
//!   or live rollovers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use budget_app_services::{normalize_historical_category_name, parse_monthly_sheet_tsv};
use budget_domain::enums::{MonthStatus, TransactionSource, TransactionStatus};
use budget_domain::ids::{CategoryId, MonthId, TransactionId};
use budget_domain::month::Month;
use budget_domain::repositories::{
    BudgetRepository, MonthRepository, TransactionRepository, UserRepository,
};
use budget_domain::transaction::Transaction;
use budget_domain::uow::UowProviderExt;
use budget_infrastructure::{
    PostgresBudgetRepository, PostgresMonthRepository, PostgresTransactionRepository,
    PostgresUserRepository, SeaOrmUowProvider, run_pending_migrations,
};
use chrono::{Datelike, Utc};
use sea_orm::Database;

// One-shot CLI: argument parsing -> connect -> backfill -> report, in order; splitting it would
// scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let email = arg_value(&args, "--email").ok_or("missing required --email <addr>")?;
    let year: i32 = arg_value(&args, "--year")
        .ok_or("missing required --year <YYYY>")?
        .parse()?;
    let dir = PathBuf::from(arg_value(&args, "--dir").ok_or("missing required --dir <path>")?);

    let db_url = std::env::var("DATABASE_URL")?;
    let mig_db = Database::connect(&db_url).await?;
    run_pending_migrations(&mig_db).await?;

    let users = PostgresUserRepository::new(Database::connect(&db_url).await?);
    let budgets = PostgresBudgetRepository::new(Database::connect(&db_url).await?);
    let months = Arc::new(PostgresMonthRepository::new(
        Database::connect(&db_url).await?,
    ));
    let transactions = Arc::new(PostgresTransactionRepository::new(
        Database::connect(&db_url).await?,
    ));
    let uow_provider = SeaOrmUowProvider::new(Database::connect(&db_url).await?);

    let user = users
        .find_by_email(&email)
        .await?
        .ok_or_else(|| format!("user not found: {email}"))?;
    let cutover_ym = (
        user.tracking_start_date.year(),
        i32::try_from(user.tracking_start_date.month())?,
    );

    // Safety invariant (BUDGET-CUTOVER-1): require the live cutover month to
    // ALREADY exist so MonthLifecycleService::ensure_current_month (which uses
    // find_latest) can never compute a rollover from a backfilled closed month.
    if months
        .find_by_year_month(user.id, cutover_ym.0, cutover_ym.1)
        .await?
        .is_none()
    {
        return Err(format!(
            "live cutover month {:04}-{:02} must exist before backfilling historical months (BUDGET-CUTOVER-1)",
            cutover_ym.0, cutover_ym.1
        )
        .into());
    }

    let budget = budgets
        .find_current(user.id)
        .await?
        .ok_or("no active budget found for user")?;
    let categories = budgets.list_categories(budget.id).await?;

    let mut cat_by_norm: HashMap<String, CategoryId> = HashMap::new();
    let mut rollover_cat_id: Option<CategoryId> = None;
    for c in &categories {
        cat_by_norm.insert(normalize_historical_category_name(&c.name), c.id);
        if c.is_rollover_bucket {
            rollover_cat_id = Some(c.id);
        }
    }
    let rollover_cat_id = rollover_cat_id
        .ok_or("active budget has no rollover ('Other') bucket; refusing uncategorized backfill")?;

    let now = Utc::now();
    let mut imported_months: u32 = 0;
    let mut imported_txns: usize = 0;

    for month_num in 1_u32..=12_u32 {
        let path = dir.join(format!("{month_num:02}.tsv"));
        if !path.exists() {
            continue;
        }
        let month_i32 = i32::try_from(month_num)?;
        if (year, month_i32) >= cutover_ym {
            println!(
                "SKIP {year}-{month_num:02}: >= cutover month {:04}-{:02} [BUDGET-CUTOVER-1]",
                cutover_ym.0, cutover_ym.1
            );
            continue;
        }

        if months
            .find_by_year_month(user.id, year, month_i32)
            .await?
            .is_some()
        {
            println!("SKIP {year}-{month_num:02}: already exists");
            continue;
        }

        let tsv = std::fs::read_to_string(&path)?;
        let parsed = parse_monthly_sheet_tsv(year, month_num, &tsv)?;

        let month_row = Month {
            id: MonthId::generate(),
            user_id: user.id,
            budget_id: budget.id,
            year,
            month: month_i32,
            status: MonthStatus::Closed,
            opened_at: now,
            closed_at: Some(now),
        };

        // Pre-build all transaction rows before opening the DB transaction.
        let mut to_save: Vec<Transaction> = Vec::with_capacity(parsed.entries.len());
        let mut warned_headers: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for entry in parsed.entries {
            if entry.date.year() != year || entry.date.month() != month_num {
                continue;
            }
            let norm = normalize_historical_category_name(&entry.category_name);
            let cat_id = if let Some(id) = cat_by_norm.get(&norm).copied() {
                id
            } else {
                if warned_headers.insert(entry.category_name.clone()) {
                    eprintln!(
                        "WARN {year}-{month_num:02}: unmapped category '{}' -> Other",
                        entry.category_name
                    );
                }
                rollover_cat_id
            };
            to_save.push(Transaction {
                id: TransactionId::generate(),
                user_id: user.id,
                month_id: month_row.id,
                category_id: Some(cat_id),
                account_id: None,
                date: entry.date,
                amount: entry.amount,
                description: format!("Historical sheet ({})", entry.category_name),
                source: TransactionSource::Manual,
                plaid_transaction_id: None,
                status: TransactionStatus::Settled,
                income_kind: None,
                is_rollover: false,
                is_fund_draw: false,
                is_carryover_correction: false,
                split_parent_id: None,
                held_label: None,
                local_name: None,
                matched_transaction_id: None,
                comment: Some("Backfilled from historical spreadsheet".to_owned()),
                is_transfer: false,
                plaid_category: None,
                created_at: now,
                updated_at: now,
            });
        }

        // Atomic per-month transaction (ARCH-EXPLICIT-TX-1): partial failure
        // rolls back the month row too so re-running stays cleanly idempotent.
        let month_txn_count = to_save.len();
        let months_ref = Arc::clone(&months);
        let txns_ref = Arc::clone(&transactions);
        uow_provider
            .run(move |uow| {
                Box::pin(async move {
                    months_ref.save(&month_row, Some(uow)).await?;
                    for txn in &to_save {
                        txns_ref.save(txn, Some(uow)).await?;
                    }
                    Ok(())
                })
            })
            .await?;

        imported_months += 1;
        imported_txns += month_txn_count;
        println!("IMPORTED {year}-{month_num:02}: {month_txn_count} settled entries (closed)");
    }

    println!(
        "Done. Imported {imported_months} historical month(s), {imported_txns} transaction(s)."
    );
    Ok(())
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}
