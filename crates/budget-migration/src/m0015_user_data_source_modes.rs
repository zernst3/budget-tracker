//! m0015 — Add the per-user data-source mode switches (`users.ledger_plaid_mode`,
//! `users.portfolio_plaid_mode`).
//!
//! Each flag picks the single source of truth for one surface:
//! - `FALSE` (default) — **CSV / Local mode**: CSV uploads, Paste Pending, manual
//!   pending-charge matching, and manual deletion of pending rows are the workflow.
//! - `TRUE` — **Plaid mode**: whatever Plaid returns is authoritative; the CSV
//!   override workarounds are hidden and rejected server-side.
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): two `NOT NULL DEFAULT
//! FALSE` columns, idempotent via `IF NOT EXISTS` (`PROC-CI-MIGRATION-HYGIENE-1`).
//! No user data is seeded; every existing user lands in CSV mode, which matches
//! today's behavior.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0015_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0015_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0015_UP_DDL: &str = r"
ALTER TABLE users
    ADD COLUMN IF NOT EXISTS ledger_plaid_mode BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS portfolio_plaid_mode BOOLEAN NOT NULL DEFAULT FALSE;
";

const M0015_DOWN_DDL: &str = r"
ALTER TABLE users
    DROP COLUMN IF EXISTS portfolio_plaid_mode,
    DROP COLUMN IF EXISTS ledger_plaid_mode;
";
