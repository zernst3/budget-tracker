//! m0025 — Add `cash_balances.available`: the bank's own "available" figure.
//!
//! Plaid's `/accounts/balance/get` returns two numbers for a depository
//! account: `balances.current` (the posted balance, already stored as
//! `balance`) and `balances.available` (what the bank says can be spent now,
//! usually net of pending charges and holds). The Cash flow page
//! (`/cash-flow`) shows both, so the sync now keeps `available` too.
//!
//! Nullable on purpose: CSV-imported and hand-entered balances have no bank
//! "available" figure, and Plaid omits it for some accounts. A NULL means
//! "the bank did not say"; the page then computes posted minus pending out
//! and labels it as computed. `available` is a BALANCE (a stock), never a flow,
//! and never enters budget math (`BUDGET-CASH-1`); NUMERIC money, never a float
//! (`BUDGET-MONEY-1`).
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): one nullable column,
//! idempotent via `IF NOT EXISTS` (`PROC-CI-MIGRATION-HYGIENE-1`). No user data
//! is seeded. No new FK or WHERE column, so no index (`SQL-DB-INDEX-1/2`).

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0025_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0025_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0025_UP_DDL: &str = r"
ALTER TABLE cash_balances
    ADD COLUMN IF NOT EXISTS available NUMERIC NULL;
";

const M0025_DOWN_DDL: &str = r"
ALTER TABLE cash_balances DROP COLUMN IF EXISTS available;
";
