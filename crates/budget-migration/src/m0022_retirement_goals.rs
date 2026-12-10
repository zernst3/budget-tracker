//! m0022 — Add `retirement_goals`: the owner's retirement goals profile, one
//! row per user (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §1, stage 1).
//!
//! Every field except the key and the audit timestamps is NULLABLE: the owner
//! does not know several of them yet, and the review must say "not enough
//! data" rather than assume a value. Ranges are stored as a `_low` / `_high`
//! pair; either end may be missing, and when both are present `low <= high`.
//!
//! - `target_monthly_spending_*` is NET monthly spending in dollars of
//!   `spending_base_year` (the form defaults that year to 2026).
//! - `withdrawal_rate_*_pct` is the owner's VARIABLE-PERCENTAGE withdrawal: an
//!   ANNUAL percentage of whatever the balance is at the time (5–6% a year,
//!   about 0.42–0.5% a month), so income floats with the market and the
//!   portfolio is never over-drawn. It is not a fixed-dollar "4% rule" rate.
//!   Only the annual rate is stored; the monthly equivalent is derived.
//! - Percentages are stored as percent values (`5.5` = 5.5%), `NUMERIC(7,3)`.
//! - Employer 401(k) match: free text, or a match % plus a cap (% of pay).
//! - Social Security / pension / partner income: each a nullable "include it"
//!   flag plus an optional monthly amount.
//!
//! Audit columns: user-generated content (`SQL-AUDIT-COLUMNS-1`):
//! `created_at` + `updated_at`, attributed by the `user_id` key. `user_id` is
//! the primary key (one row per user), so its index is the PK index
//! (`SQL-DB-INDEX-1`).
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): one new table,
//! idempotent via `IF NOT EXISTS` (`PROC-CI-MIGRATION-HYGIENE-1`). No user
//! data is seeded.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0022_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0022_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0022_UP_DDL: &str = r"
CREATE TABLE IF NOT EXISTS retirement_goals (
    user_id                       UUID          PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    birth_year                    INTEGER       NULL,
    retirement_age_low            INTEGER       NULL,
    retirement_age_high           INTEGER       NULL,
    target_monthly_spending_low   NUMERIC(18,2) NULL,
    target_monthly_spending_high  NUMERIC(18,2) NULL,
    spending_base_year            INTEGER       NULL,
    inflation_pct                 NUMERIC(7,3)  NULL,
    nominal_return_low_pct        NUMERIC(7,3)  NULL,
    nominal_return_high_pct       NUMERIC(7,3)  NULL,
    withdrawal_rate_low_pct       NUMERIC(7,3)  NULL,
    withdrawal_rate_high_pct      NUMERIC(7,3)  NULL,
    retirement_tax_rate_pct       NUMERIC(7,3)  NULL,
    employer_match_text           TEXT          NULL,
    employer_match_pct            NUMERIC(7,3)  NULL,
    employer_match_cap_pct        NUMERIC(7,3)  NULL,
    include_social_security       BOOLEAN       NULL,
    social_security_monthly       NUMERIC(18,2) NULL,
    include_pension               BOOLEAN       NULL,
    pension_monthly               NUMERIC(18,2) NULL,
    include_partner_income        BOOLEAN       NULL,
    partner_income_monthly        NUMERIC(18,2) NULL,
    target_allocation             TEXT          NULL,
    standing_rules                TEXT          NULL,
    created_at                    TIMESTAMPTZ   NOT NULL,
    updated_at                    TIMESTAMPTZ   NOT NULL,
    -- A range's ends, when both are present, are in order. The domain
    -- constructor checks the same thing first (ARCH-BOUNDARY-VALIDATION-1);
    -- these are the last line of defence.
    CONSTRAINT ck_retirement_goals_age_range CHECK (
        retirement_age_low IS NULL OR retirement_age_high IS NULL
        OR retirement_age_low <= retirement_age_high),
    CONSTRAINT ck_retirement_goals_spending_range CHECK (
        target_monthly_spending_low IS NULL OR target_monthly_spending_high IS NULL
        OR target_monthly_spending_low <= target_monthly_spending_high),
    CONSTRAINT ck_retirement_goals_return_range CHECK (
        nominal_return_low_pct IS NULL OR nominal_return_high_pct IS NULL
        OR nominal_return_low_pct <= nominal_return_high_pct),
    CONSTRAINT ck_retirement_goals_withdrawal_range CHECK (
        withdrawal_rate_low_pct IS NULL OR withdrawal_rate_high_pct IS NULL
        OR withdrawal_rate_low_pct <= withdrawal_rate_high_pct)
);
";

const M0022_DOWN_DDL: &str = r"
DROP TABLE IF EXISTS retirement_goals;
";
