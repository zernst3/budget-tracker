//! m0019 — Add `login_challenges`: the emailed sign-in codes.
//!
//! The second sign-in step (`budget_domain::login_code`). One row per code
//! sent: the Argon2 hash of the code (never the code), its expiry, the wrong
//! tries made against it, and when it was used. Deleting the user deletes
//! their challenges (`ON DELETE CASCADE`). The index serves "the user's newest
//! challenge", the only one that counts.
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): a new table, idempotent
//! via `IF NOT EXISTS`. No user data is seeded.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0019_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0019_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0019_UP_DDL: &str = r"
CREATE TABLE IF NOT EXISTS login_challenges (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    consumed_at TIMESTAMPTZ NULL
);
CREATE INDEX IF NOT EXISTS ix_login_challenges_user_created
    ON login_challenges (user_id, created_at DESC);
";

const M0019_DOWN_DDL: &str = r"
DROP INDEX IF EXISTS ix_login_challenges_user_created;
DROP TABLE IF EXISTS login_challenges;
";
