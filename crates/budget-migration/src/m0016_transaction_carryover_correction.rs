//! m0016 — Add `transactions.is_carryover_correction`.
//!
//! A carryover correction is a system row posted in the current month when a
//! change lands in a month whose net was already carried forward
//! (`BUDGET-ROLLOVER-INTEGRITY-1`): e.g. a March pending charge settled by an
//! April bank charge, or a late-imported row dated in a closed month. The posted
//! rollover rows are never edited; the correction is the auditable line that
//! carries the difference forward so a charge counts exactly once
//! (`BUDGET-NO-DOUBLE-CHARGE-1`).
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): one `NOT NULL DEFAULT
//! FALSE` column, idempotent via `IF NOT EXISTS`. No user data is seeded.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0016_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0016_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0016_UP_DDL: &str = r"
ALTER TABLE transactions
    ADD COLUMN IF NOT EXISTS is_carryover_correction BOOLEAN NOT NULL DEFAULT FALSE;
";

const M0016_DOWN_DDL: &str = r"
ALTER TABLE transactions
    DROP COLUMN IF EXISTS is_carryover_correction;
";
