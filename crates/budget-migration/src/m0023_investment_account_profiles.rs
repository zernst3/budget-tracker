//! m0023 — Add `investment_account_profiles`: what each investment account is
//! for retirement purposes (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §3, stage 1).
//!
//! One row per account, keyed to `accounts.id` by a real FOREIGN KEY (owner
//! requirement), UNIQUE per account. Retiring at 50–55 is mostly a question
//! of what can be reached before 59½, so each account says:
//!
//! - `kind`: taxable, traditional 401(k), traditional IRA, Roth 401(k), Roth
//!   IRA, HSA or other (a new pg-enum, `RUST-ENTITIES-12`);
//! - `access_age`: the age its money becomes usable without penalty (the form
//!   shows 59.5 as the default; stored as entered, `NUMERIC(4,1)`);
//! - `rule_of_55_eligible`: whether a 401(k) can be drawn at 55 if the job
//!   ends in or after the year the owner turns 55;
//! - `notes`: free text.
//!
//! Every field but the keys is NULLABLE: the form is all optional.
//!
//! Known gap: `positions` and `cash_balances` name accounts only by the
//! `account_label` string, not by `accounts.id`. A holding whose label has no
//! `accounts` row (CSV uploads, Plaid investment-only logins) cannot have a
//! profile until a row exists; the form lists it as "no account record"
//! rather than inventing one.
//!
//! Audit columns: user-generated content (`SQL-AUDIT-COLUMNS-1`). Indexes: the
//! UNIQUE index on `account_id` doubles as its FK index, and `user_id` gets its
//! own (`SQL-DB-INDEX-1`, `SQL-DB-INDEX-2`: the editor lists by user).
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
            .execute_unprepared(M0023_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0023_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0023_UP_DDL: &str = r"
-- pg-enum (RUST-ENTITIES-12), mirrored by
-- budget_entities::investment_account_profiles::InvestmentAccountKind.
-- CREATE TYPE has no IF NOT EXISTS, so a re-run swallows the duplicate.
DO $$
BEGIN
    CREATE TYPE investment_account_kind AS ENUM
        ('taxable', 'traditional_401k', 'traditional_ira', 'roth_401k', 'roth_ira', 'hsa', 'other');
EXCEPTION
    WHEN duplicate_object THEN NULL;
END
$$;

CREATE TABLE IF NOT EXISTS investment_account_profiles (
    id                  UUID                    PRIMARY KEY,
    user_id             UUID                    NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    account_id          UUID                    NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    kind                investment_account_kind NULL,
    access_age          NUMERIC(4,1)            NULL,
    rule_of_55_eligible BOOLEAN                 NULL,
    notes               TEXT                    NULL,
    created_at          TIMESTAMPTZ             NOT NULL,
    updated_at          TIMESTAMPTZ             NOT NULL,
    CONSTRAINT ck_investment_account_profiles_access_age CHECK (
        access_age IS NULL OR (access_age >= 0 AND access_age <= 120))
);
-- One profile per account; also the account_id FK index (SQL-DB-INDEX-1).
CREATE UNIQUE INDEX IF NOT EXISTS ux_investment_account_profiles_account
    ON investment_account_profiles (account_id);
CREATE INDEX IF NOT EXISTS ix_investment_account_profiles_user_id
    ON investment_account_profiles (user_id);
";

const M0023_DOWN_DDL: &str = r"
DROP TABLE IF EXISTS investment_account_profiles;
DROP TYPE IF EXISTS investment_account_kind;
";
