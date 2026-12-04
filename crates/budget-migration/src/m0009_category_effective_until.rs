//! m0009 — Soft-delete `effective_until` date on `categories`.
//!
//! Expand-only additive migration (`ARCH-EXPAND-CONTRACT-1`,
//! `PROC-CI-MIGRATION-HYGIENE-1`): adds a nullable `DATE` column
//! `effective_until` to `categories`. When `NULL`, the category is active
//! indefinitely within its budget version. When set (e.g. `2026-12-31` when
//! retired during December 2026), the category remains active through that
//! calendar date — preserving all historical and current-month transactions and
//! FK integrity — and disappears starting the following month (`2027-01-01`).

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(CATEGORY_EFFECTIVE_UNTIL_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(CATEGORY_EFFECTIVE_UNTIL_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const CATEGORY_EFFECTIVE_UNTIL_UP_DDL: &str = r"
ALTER TABLE categories
    ADD COLUMN IF NOT EXISTS effective_until DATE NULL;
";

const CATEGORY_EFFECTIVE_UNTIL_DOWN_DDL: &str = r"
ALTER TABLE categories
    DROP COLUMN IF EXISTS effective_until;
";
