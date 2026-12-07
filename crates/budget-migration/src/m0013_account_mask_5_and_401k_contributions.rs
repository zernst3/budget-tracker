//! m0013 — Widen `account_mask` to `VARCHAR(5)` (3–5 digits) and add
//! `portfolio_account_settings` for per-account 401(k)/payroll contribution
//! estimation with `api_managed` superseding guard (`ARCH-EXPAND-CONTRACT-1`,
//! `BUDGET-MONEY-1`, `SQL-DB-INDEX-1`).

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0013_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0013_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0013_UP_DDL: &str = r"
ALTER TABLE accounts
    ALTER COLUMN account_mask TYPE VARCHAR(5);

ALTER TABLE positions
    ALTER COLUMN account_mask TYPE VARCHAR(5);

CREATE TABLE IF NOT EXISTS portfolio_account_settings (
    user_id                    UUID           NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account_label              TEXT           NOT NULL,
    auto_payroll_enabled       BOOLEAN        NOT NULL DEFAULT false,
    per_paycheck_amount        NUMERIC(18, 2) NOT NULL DEFAULT 0,
    last_applied_paycheck_date DATE           NULL,
    api_managed                BOOLEAN        NOT NULL DEFAULT false,
    updated_at                 TIMESTAMPTZ    NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_id, account_label)
);

CREATE INDEX IF NOT EXISTS ix_portfolio_account_settings_user_id
    ON portfolio_account_settings (user_id);
";

const M0013_DOWN_DDL: &str = r"
DROP INDEX IF EXISTS ix_portfolio_account_settings_user_id;
DROP TABLE IF EXISTS portfolio_account_settings;
";
