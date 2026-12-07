//! m0010 — External aggregator sync health & reported balances
//! (`external_sync_connections`).
//!
//! Expand-only additive migration (`ARCH-EXPAND-CONTRACT-1`,
//! `PROC-CI-MIGRATION-HYGIENE-1`, `SQL-DB-INDEX-1`, `SQL-DB-INDEX-2`,
//! `SQL-AUDIT-COLUMNS-1`, `BUDGET-MONEY-1`):
//!
//! Tracks per-account connection status (`active`, `relink`, `error`,
//! `not_found`, `not_supported`, `stalled`), last-synced timestamps, and
//! reported total balances across external providers (`lunch_money`,
//! `snaptrade`) so the app can:
//! - surface dropped-connection warnings and badge affected holdings
//!   `Estimated (connection dropped)` without ever wiping positions;
//! - detect silent sync stalls (> 5 days); and
//! - run the Morgan Stanley (and investment account) balance-drift detector
//!   against live-priced holdings + cash (threshold: > 1% or > $50).

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(EXTERNAL_SYNC_HEALTH_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(EXTERNAL_SYNC_HEALTH_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const EXTERNAL_SYNC_HEALTH_UP_DDL: &str = r"
CREATE TABLE IF NOT EXISTS external_sync_connections (
    id                  UUID        PRIMARY KEY,
    user_id             UUID        NOT NULL,
    provider            TEXT        NOT NULL,
    external_account_id TEXT        NOT NULL,
    institution_name    TEXT        NOT NULL,
    account_label       TEXT        NOT NULL,
    account_type        TEXT        NOT NULL,
    status              TEXT        NOT NULL,
    reported_balance    NUMERIC     NULL,
    last_synced_at      TIMESTAMPTZ NULL,
    last_checked_at     TIMESTAMPTZ NOT NULL,
    error_message       TEXT        NULL
);

DO $$
BEGIN
    ALTER TABLE external_sync_connections
        ADD CONSTRAINT fk_external_sync_connections_user_id
        FOREIGN KEY (user_id)
        REFERENCES users (id)
        ON DELETE CASCADE;
EXCEPTION
    WHEN duplicate_object THEN NULL;
END
$$;

-- SQL-DB-INDEX-1: FK column index declared in the same migration.
CREATE INDEX IF NOT EXISTS ix_external_sync_connections_user_id
    ON external_sync_connections (user_id);

-- Natural upsert key per (user, provider, external account).
CREATE UNIQUE INDEX IF NOT EXISTS uq_external_sync_connections_user_provider_ext
    ON external_sync_connections (user_id, provider, external_account_id);

-- SQL-DB-INDEX-2: lookup index for per-provider sync reads.
CREATE INDEX IF NOT EXISTS ix_external_sync_connections_user_provider
    ON external_sync_connections (user_id, provider);
";

const EXTERNAL_SYNC_HEALTH_DOWN_DDL: &str = r"
DROP INDEX IF EXISTS ix_external_sync_connections_user_provider;
DROP INDEX IF EXISTS uq_external_sync_connections_user_provider_ext;
DROP INDEX IF EXISTS ix_external_sync_connections_user_id;
ALTER TABLE IF EXISTS external_sync_connections
    DROP CONSTRAINT IF EXISTS fk_external_sync_connections_user_id;
DROP TABLE IF EXISTS external_sync_connections;
";

#[cfg(test)]
mod tests {
    use super::{EXTERNAL_SYNC_HEALTH_DOWN_DDL, EXTERNAL_SYNC_HEALTH_UP_DDL};

    #[test]
    fn up_creates_table_fk_indexes_and_numeric_balance_idempotently() {
        assert!(
            EXTERNAL_SYNC_HEALTH_UP_DDL
                .contains("CREATE TABLE IF NOT EXISTS external_sync_connections")
        );
        assert!(EXTERNAL_SYNC_HEALTH_UP_DDL.contains("reported_balance    NUMERIC     NULL"));
        assert!(EXTERNAL_SYNC_HEALTH_UP_DDL.contains("fk_external_sync_connections_user_id"));
        assert!(
            EXTERNAL_SYNC_HEALTH_UP_DDL
                .contains("CREATE INDEX IF NOT EXISTS ix_external_sync_connections_user_id")
        );
        assert!(
            EXTERNAL_SYNC_HEALTH_UP_DDL.contains("uq_external_sync_connections_user_provider_ext")
        );
        assert!(
            EXTERNAL_SYNC_HEALTH_DOWN_DDL
                .contains("DROP TABLE IF EXISTS external_sync_connections")
        );
    }
}
