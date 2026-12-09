//! m0017 — Plaid sync consolidation (`docs/PLAID_SYNC_DESIGN.md` §2.2, §2.7).
//!
//! - `users.ledger_plaid_since DATE NULL`: the `America/New_York` date the Ledger
//!   was last switched to Plaid mode. Plaid transactions dated before it are
//!   skipped, so rows already imported from CSV are never imported twice at the
//!   switch. `NULL` until the first switch.
//! - A unique index on `plaid_items (user_id, access_token_ref)`: each Key Vault
//!   token is registered as exactly one local item (its cursor's home).
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`), idempotent via
//! `IF NOT EXISTS` (`PROC-CI-MIGRATION-HYGIENE-1`). No user data is seeded.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0017_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0017_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0017_UP_DDL: &str = r"
ALTER TABLE users ADD COLUMN IF NOT EXISTS ledger_plaid_since DATE NULL;
CREATE UNIQUE INDEX IF NOT EXISTS uq_plaid_items_user_token_ref
    ON plaid_items (user_id, access_token_ref);
";

const M0017_DOWN_DDL: &str = r"
DROP INDEX IF EXISTS uq_plaid_items_user_token_ref;
ALTER TABLE users DROP COLUMN IF EXISTS ledger_plaid_since;
";
