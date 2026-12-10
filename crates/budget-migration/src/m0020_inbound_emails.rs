//! m0020 — Add `inbound_emails`: every email Mailgun forwards to the app.
//!
//! The Amazon store card has no Plaid link, so its orders reach the ledger as
//! forwarded Amazon emails (`docs/AMAZON_EMAIL_INGEST.md`). One row per email
//! received, written before anything else happens to it:
//!
//! - `message_id` (the email's own `Message-Id`) is UNIQUE per user, so a
//!   retried delivery, e.g. after a cold-start timeout, is recognised and does
//!   nothing a second time.
//! - `mailgun_token` is UNIQUE, so a captured, correctly signed request cannot
//!   be replayed.
//! - `kind` says what the email was, `outcome` what the app did with it.
//!   `needs_review` rows are listed on `/pending` until the owner dismisses
//!   them (`reviewed_at`).
//! - `transaction_id` points at the ledger row the email created or settled.
//!   Deleting that row keeps the email record (`ON DELETE SET NULL`).
//!
//! The email body is never stored: only the subject, the order number and,
//! for review rows, the reason.
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): two new pg-enums and a
//! new table, idempotent via guarded `CREATE TYPE` and `IF NOT EXISTS`. No user
//! data is seeded.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0020_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0020_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0020_UP_DDL: &str = r"
-- pg-enums (RUST-ENTITIES-12), mirrored by budget_entities::inbound_emails.
-- CREATE TYPE has no IF NOT EXISTS, so a re-run swallows the duplicate.
DO $$
BEGIN
    CREATE TYPE inbound_email_kind AS ENUM
        ('order', 'shipment', 'cancellation', 'refund', 'forwarding_confirmation', 'other');
EXCEPTION
    WHEN duplicate_object THEN NULL;
END
$$;
DO $$
BEGIN
    CREATE TYPE inbound_email_outcome AS ENUM
        ('applied', 'already_applied', 'ignored', 'needs_review');
EXCEPTION
    WHEN duplicate_object THEN NULL;
END
$$;

CREATE TABLE IF NOT EXISTS inbound_emails (
    id             UUID                  PRIMARY KEY,
    user_id        UUID                  NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    message_id     TEXT                  NOT NULL,
    mailgun_token  TEXT                  NOT NULL,
    received_at    TIMESTAMPTZ           NOT NULL,
    sender         TEXT                  NOT NULL,
    subject        TEXT                  NOT NULL,
    kind           inbound_email_kind    NOT NULL,
    outcome        inbound_email_outcome NOT NULL,
    order_number   TEXT                  NULL,
    transaction_id UUID                  NULL REFERENCES transactions(id) ON DELETE SET NULL,
    detail         TEXT                  NULL,
    reviewed_at    TIMESTAMPTZ           NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_inbound_emails_user_message
    ON inbound_emails (user_id, message_id);
CREATE UNIQUE INDEX IF NOT EXISTS ux_inbound_emails_mailgun_token
    ON inbound_emails (mailgun_token);
CREATE INDEX IF NOT EXISTS ix_inbound_emails_open_review
    ON inbound_emails (user_id, received_at)
    WHERE outcome = 'needs_review' AND reviewed_at IS NULL;
CREATE INDEX IF NOT EXISTS ix_inbound_emails_transaction
    ON inbound_emails (transaction_id);
";

const M0020_DOWN_DDL: &str = r"
DROP TABLE IF EXISTS inbound_emails;
DROP TYPE IF EXISTS inbound_email_outcome;
DROP TYPE IF EXISTS inbound_email_kind;
";
