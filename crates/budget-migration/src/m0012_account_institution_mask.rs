//! m0012 — Nullable `institution_name` and `account_mask` (last 4 digits) on
//! `accounts` and `positions`.
//!
//! Expand-only additive migration (`ARCH-EXPAND-CONTRACT-1`,
//! `PROC-CI-MIGRATION-HYGIENE-1`): adds nullable `institution_name TEXT` and
//! `account_mask VARCHAR(4)` columns to `accounts` (budget checking/credit
//! accounts) and `positions` (brokerage holdings) so uploaded CSVs and API
//! connections can tie every transaction and holding to its bank/brokerage and
//! last 4 account digits without breaking existing rows.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(ACCOUNT_INSTITUTION_MASK_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(ACCOUNT_INSTITUTION_MASK_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const ACCOUNT_INSTITUTION_MASK_UP_DDL: &str = r"
ALTER TABLE accounts
    ADD COLUMN IF NOT EXISTS institution_name TEXT NULL,
    ADD COLUMN IF NOT EXISTS account_mask VARCHAR(4) NULL;

ALTER TABLE positions
    ADD COLUMN IF NOT EXISTS institution_name TEXT NULL,
    ADD COLUMN IF NOT EXISTS account_mask VARCHAR(4) NULL;
";

const ACCOUNT_INSTITUTION_MASK_DOWN_DDL: &str = r"
ALTER TABLE positions
    DROP COLUMN IF EXISTS account_mask,
    DROP COLUMN IF EXISTS institution_name;

ALTER TABLE accounts
    DROP COLUMN IF EXISTS account_mask,
    DROP COLUMN IF EXISTS institution_name;
";
