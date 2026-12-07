//! m0011 — Exact `monthly_amount_override` on `paycheck_config`.
//!
//! Expand-only additive migration (`ARCH-EXPAND-CONTRACT-1`,
//! `PROC-CI-MIGRATION-HYGIENE-1`, `BUDGET-MONEY-1`): adds a nullable
//! `NUMERIC(18, 2)` column `monthly_amount_override` to `paycheck_config`.
//! When set (e.g. `$5,836.03` for semimonthly paychecks with unequal commuter
//! benefit deductions), `ConfigDrivenIncomeExpectation` uses this exact monthly
//! net pay directly instead of `2 × per_paycheck`.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(PAYCHECK_MONTHLY_OVERRIDE_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(PAYCHECK_MONTHLY_OVERRIDE_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const PAYCHECK_MONTHLY_OVERRIDE_UP_DDL: &str = r"
ALTER TABLE paycheck_config
    ADD COLUMN IF NOT EXISTS monthly_amount_override NUMERIC(18, 2) NULL;
";

const PAYCHECK_MONTHLY_OVERRIDE_DOWN_DDL: &str = r"
ALTER TABLE paycheck_config
    DROP COLUMN IF EXISTS monthly_amount_override;
";
