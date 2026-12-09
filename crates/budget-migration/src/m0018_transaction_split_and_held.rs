//! m0018 — Add `transactions.split_parent_id` and `transactions.held_label`.
//!
//! Two ways a single bank row stops being one budget line
//! (`docs/PLAID_SYNC_DESIGN.md` §2.11):
//!
//! - **Split.** One payment that is several things at once (a sublet's first
//!   payment: December rent plus a refundable security deposit) is divided into
//!   parts. Each part is a manual row whose `split_parent_id` names the bank row;
//!   the bank row itself becomes a transfer (`is_transfer = true`), so it is kept
//!   for cash flow and excluded from budget math exactly like a card payment,
//!   and only the parts count. Deleting the bank row deletes its parts
//!   (`ON DELETE CASCADE`): a payment that never happened has no parts.
//! - **Held money.** Money that is not the user's to spend: received and owed back
//!   (a security deposit), or paid out and owed back to the user. The row is a
//!   transfer (excluded from budget math) and `held_label` names the balance it
//!   belongs to; the label's sum is what is still held.
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): two nullable columns and
//! partial indexes, idempotent via `IF NOT EXISTS`. No user data is seeded.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0018_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0018_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0018_UP_DDL: &str = r"
ALTER TABLE transactions
    ADD COLUMN IF NOT EXISTS split_parent_id UUID NULL
        REFERENCES transactions(id) ON DELETE CASCADE;
ALTER TABLE transactions
    ADD COLUMN IF NOT EXISTS held_label TEXT NULL;
CREATE INDEX IF NOT EXISTS ix_transactions_split_parent_id
    ON transactions (split_parent_id) WHERE split_parent_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS ix_transactions_held_label
    ON transactions (user_id, held_label) WHERE held_label IS NOT NULL;
";

const M0018_DOWN_DDL: &str = r"
DROP INDEX IF EXISTS ix_transactions_held_label;
DROP INDEX IF EXISTS ix_transactions_split_parent_id;
ALTER TABLE transactions DROP COLUMN IF EXISTS held_label;
ALTER TABLE transactions DROP COLUMN IF EXISTS split_parent_id;
";
