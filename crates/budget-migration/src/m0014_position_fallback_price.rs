//! m0014 — Add nullable `manual_unit_price` and `benchmark_base_price` to
//! `positions` so any unpriced holding (e.g. workplace 401(k) CITs or private
//! plan funds at any brokerage) retains its CSV baseline value and scales by
//! S&P 500 (`SPY`) swings since upload (`ARCH-EXPAND-CONTRACT-1`,
//! `BUDGET-MONEY-1`).

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0014_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0014_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0014_UP_DDL: &str = r"
ALTER TABLE positions
    ADD COLUMN IF NOT EXISTS manual_unit_price NUMERIC(18, 6) NULL,
    ADD COLUMN IF NOT EXISTS benchmark_base_price NUMERIC(18, 6) NULL;
";

const M0014_DOWN_DDL: &str = r"
ALTER TABLE positions
    DROP COLUMN IF EXISTS benchmark_base_price,
    DROP COLUMN IF EXISTS manual_unit_price;
";
