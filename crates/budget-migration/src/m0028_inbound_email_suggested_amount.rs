//! m0028 — Save the reader's suggested amount on `inbound_emails`
//! (`docs/AMAZON_EMAIL_INGEST.md`).
//!
//! When an order-like forwarded email lands in `/pending` for review (for
//! example, an unverified total or a closed month), storing the positive dollar
//! figure the reader saw lets the review card pre-fill the amount box for the
//! owner to confirm with one click. Existing rows and non-order emails stay
//! `NULL` (their box starts empty, or they show no box at all).
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): nullable column,
//! `NUMERIC(18, 2)` matching `BUDGET-MONEY-1` / `DOMAIN-8`. No data is
//! rewritten or seeded.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0028_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0028_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0028_UP_DDL: &str = r"
ALTER TABLE inbound_emails
    ADD COLUMN IF NOT EXISTS suggested_amount NUMERIC(18, 2) NULL;
";

const M0028_DOWN_DDL: &str = r"
ALTER TABLE inbound_emails
    DROP COLUMN IF EXISTS suggested_amount;
";
