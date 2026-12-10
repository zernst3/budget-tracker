//! m0021 — Add `transactions.local_name`: the owner's own name for a row.
//!
//! A bank descriptor ("MSFT *  E0400ABCDE 800-642-7676 WA") stays in
//! `description` exactly as the bank, CSV or email gave it, because matching
//! (pending take-over, duplicate checks, merchant rules) keys off the bank's
//! text. `local_name` is what the owner wants to see ("Microsoft 365"). The
//! ledger shows it when set; nothing matches on it, and no sync or take-over
//! ever overwrites it.
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): one nullable column,
//! idempotent via `IF NOT EXISTS`. No user data is seeded.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0021_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0021_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0021_UP_DDL: &str = r"
ALTER TABLE transactions
    ADD COLUMN IF NOT EXISTS local_name TEXT NULL;
";

const M0021_DOWN_DDL: &str = r"
ALTER TABLE transactions DROP COLUMN IF EXISTS local_name;
";
