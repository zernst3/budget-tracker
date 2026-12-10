//! m0024 — Add `account_value_snapshots`: one value per account per day,
//! saved by the app itself (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §6, stage 2).
//!
//! History starts the day this ships and costs no API call: the value is the
//! one the portfolio view already computed. One row per `(user_id,
//! account_label, snapshot_date)`; a second save the same day does nothing.
//!
//! - `account_label` is the key, because `positions` and `cash_balances` name
//!   accounts only by that string. `account_id` is a real FK to `accounts`
//!   when the label resolves to an account row, else NULL; deleting the
//!   account keeps its history (`ON DELETE SET NULL`).
//! - `snapshot_date` is the calendar day in the home timezone
//!   (`America/New_York`), the same day boundary the ledger uses.
//! - `value` is holdings at market value plus the account's cash, `NUMERIC`.
//! - `value_basis` says how far the value can be trusted (pg-enum
//!   `account_value_basis`, `RUST-ENTITIES-12`):
//!   `reported` (market quotes, the institution's own prices, entered cash),
//!   `estimated` (at least one holding valued by an S&P 500 proxy, a manual
//!   price, or DRIP-estimated shares), `partial` (at least one holding had no
//!   price at all and is left out of `value`).
//!
//! Audit columns: a system-managed table (`SQL-AUDIT-COLUMNS-1`): the
//! domain timestamp `captured_at`, no created/updated pair.
//!
//! Indexes: the UNIQUE `(user_id, account_label, snapshot_date)` also serves
//! the user FK and the per-user history reads; `account_id` gets its own FK
//! index (`SQL-DB-INDEX-1`, `SQL-DB-INDEX-2`).
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): a new pg-enum and a new
//! table, idempotent via a guarded `CREATE TYPE` and `IF NOT EXISTS`. No user
//! data is seeded.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0024_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0024_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0024_UP_DDL: &str = r"
DO $$
BEGIN
    CREATE TYPE account_value_basis AS ENUM ('reported', 'estimated', 'partial');
EXCEPTION
    WHEN duplicate_object THEN NULL;
END
$$;

CREATE TABLE IF NOT EXISTS account_value_snapshots (
    id            UUID                PRIMARY KEY,
    user_id       UUID                NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    account_id    UUID                NULL REFERENCES accounts (id) ON DELETE SET NULL,
    account_label TEXT                NOT NULL,
    snapshot_date DATE                NOT NULL,
    value         NUMERIC(18,2)       NOT NULL,
    value_basis   account_value_basis NOT NULL,
    captured_at   TIMESTAMPTZ         NOT NULL
);
-- One snapshot per account per day; leading user_id also covers the user FK.
CREATE UNIQUE INDEX IF NOT EXISTS ux_account_value_snapshots_user_label_date
    ON account_value_snapshots (user_id, account_label, snapshot_date);
CREATE INDEX IF NOT EXISTS ix_account_value_snapshots_account_id
    ON account_value_snapshots (account_id);
";

const M0024_DOWN_DDL: &str = r"
DROP TABLE IF EXISTS account_value_snapshots;
DROP TYPE IF EXISTS account_value_basis;
";
