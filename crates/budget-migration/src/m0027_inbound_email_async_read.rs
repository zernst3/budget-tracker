//! m0027 — Save a forwarded email first, read it afterwards
//! (`docs/AMAZON_EMAIL_INGEST.md`).
//!
//! Mailgun's webhook gives up after 10 s, but reading an email with Gemini can
//! take far longer (503 retries, fallback models). So the request now only
//! saves the email as a `received` row and answers; a background worker claims
//! it, reads it, changes the ledger and marks it `done`.
//!
//! - `status` (`received` -> `reading` -> `done`) tracks processing only. The
//!   final result stays in `outcome` (`applied`, `already_applied`, `ignored`,
//!   `needs_review`), so no pg-enum value is added and the `/pending` query and
//!   `ix_inbound_emails_open_review` are unchanged. Existing rows become
//!   `done` through the column DEFAULT (no rewrite).
//! - `attempts`, `next_attempt_at`, `claimed_until` and `last_error` drive the
//!   claim and the retry back-off. The claim is one atomic UPDATE.
//! - `from_address`, `email_text` and `email_date` hold what the reader needs.
//!   They are transient: `ck_inbound_emails_done_no_body` makes the database
//!   refuse a `done` row that still holds the text, so m0020's promise that the
//!   email body is not kept holds once an email is finished.
//! - A received row has no `kind` or `outcome` yet, so both lose NOT NULL.
//!   `ck_inbound_emails_done_has_outcome` keeps them honest: a row has them if
//!   and only if it is done. (Rolling the app back while a `received` row
//!   exists makes the old code fail to read that one row: it answers 503 for
//!   that email.)
//! - `ix_inbound_emails_unfinished` serves the single query run at startup
//!   (`SQL-DB-INDEX-2`); it only holds unfinished rows.
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): ADD COLUMN IF NOT
//! EXISTS with defaults or NULL, guarded ADD CONSTRAINT, IF NOT EXISTS index.
//! Every existing row stays valid; no data is rewritten or seeded.
//! `down` does not restore NOT NULL, since `received` rows may exist.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0027_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0027_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0027_UP_DDL: &str = r"
-- Processing state. Existing rows become 'done' via the DEFAULT, with no rewrite.
ALTER TABLE inbound_emails
    ADD COLUMN IF NOT EXISTS status          TEXT        NOT NULL DEFAULT 'done',
    ADD COLUMN IF NOT EXISTS attempts        INTEGER     NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS next_attempt_at TIMESTAMPTZ NULL,
    ADD COLUMN IF NOT EXISTS claimed_until   TIMESTAMPTZ NULL,
    ADD COLUMN IF NOT EXISTS last_error      TEXT        NULL,
    -- What the reader needs. Transient: cleared when the row is done.
    ADD COLUMN IF NOT EXISTS from_address    TEXT        NULL,
    ADD COLUMN IF NOT EXISTS email_text      TEXT        NULL,
    ADD COLUMN IF NOT EXISTS email_date      DATE        NULL;

-- A received row has no kind/outcome yet. Loosening NOT NULL keeps every
-- existing row valid.
ALTER TABLE inbound_emails ALTER COLUMN kind    DROP NOT NULL;
ALTER TABLE inbound_emails ALTER COLUMN outcome DROP NOT NULL;

DO $$
BEGIN
    ALTER TABLE inbound_emails ADD CONSTRAINT ck_inbound_emails_status
        CHECK (status IN ('received', 'reading', 'done'));
EXCEPTION
    WHEN duplicate_object THEN NULL;
END
$$;
-- The database keeps kind/outcome honest: a row has them iff it is done.
DO $$
BEGIN
    ALTER TABLE inbound_emails ADD CONSTRAINT ck_inbound_emails_done_has_outcome
        CHECK ((status = 'done') = (kind IS NOT NULL AND outcome IS NOT NULL));
EXCEPTION
    WHEN duplicate_object THEN NULL;
END
$$;
-- Privacy: a finished row holds no email text.
DO $$
BEGIN
    ALTER TABLE inbound_emails ADD CONSTRAINT ck_inbound_emails_done_no_body
        CHECK (status <> 'done' OR (email_text IS NULL AND from_address IS NULL));
EXCEPTION
    WHEN duplicate_object THEN NULL;
END
$$;

-- The startup sweep's one query. Tiny: only unfinished rows.
CREATE INDEX IF NOT EXISTS ix_inbound_emails_unfinished
    ON inbound_emails (received_at) WHERE status <> 'done';
";

const M0027_DOWN_DDL: &str = r"
DROP INDEX IF EXISTS ix_inbound_emails_unfinished;
ALTER TABLE inbound_emails DROP CONSTRAINT IF EXISTS ck_inbound_emails_done_no_body;
ALTER TABLE inbound_emails DROP CONSTRAINT IF EXISTS ck_inbound_emails_done_has_outcome;
ALTER TABLE inbound_emails DROP CONSTRAINT IF EXISTS ck_inbound_emails_status;
ALTER TABLE inbound_emails
    DROP COLUMN IF EXISTS email_date,
    DROP COLUMN IF EXISTS email_text,
    DROP COLUMN IF EXISTS from_address,
    DROP COLUMN IF EXISTS last_error,
    DROP COLUMN IF EXISTS claimed_until,
    DROP COLUMN IF EXISTS next_attempt_at,
    DROP COLUMN IF EXISTS attempts,
    DROP COLUMN IF EXISTS status;
";
