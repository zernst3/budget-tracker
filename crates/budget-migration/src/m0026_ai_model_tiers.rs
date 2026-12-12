//! m0026 — Add `ai_model_tiers`: the owner's pick of Gemini model per tier
//! (backlog item 29, owner decision 2026-12-11: a dedicated, typed table).
//!
//! One row per tier (`pro`, `flash`, `lite`); `tier` is the primary key, so one
//! pick per tier is the PK itself, and the CHECK keeps the tier names closed.
//! An unset tier falls back to `GEMINI_MODEL_IDS` (its position in that list),
//! so an empty table means "configured by env", exactly as before.
//!
//! - `model_id` is Google's id (e.g. `gemini-3.8-flash`), checked against
//!   Google's own model list when picked, never typed by hand.
//! - `display_name` is Google's display name at the time of the pick.
//!
//! Audit columns: system configuration a person edits (`SQL-AUDIT-COLUMNS-1`,
//! admin-curated): `created_by`/`created_on` + `modified_by`/`modified_on`.
//! Both `*_by` columns are FKs to `users`, each with its own index in this
//! migration (`SQL-DB-INDEX-1`). Reads are the whole (≤3-row) table, so no
//! other index is needed (`SQL-DB-INDEX-2`).
//!
//! Expand-only and additive (`ARCH-EXPAND-CONTRACT-1`): a new table, idempotent
//! via `IF NOT EXISTS`. No data is seeded.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0026_UP_DDL)
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(M0026_DOWN_DDL)
            .await?;
        Ok(())
    }
}

const M0026_UP_DDL: &str = r"
CREATE TABLE IF NOT EXISTS ai_model_tiers (
    tier         TEXT        PRIMARY KEY
                 CONSTRAINT ck_ai_model_tiers_tier CHECK (tier IN ('pro', 'flash', 'lite')),
    model_id     TEXT        NOT NULL,
    display_name TEXT        NULL,
    created_by   UUID        NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_on   TIMESTAMPTZ NOT NULL,
    modified_by  UUID        NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    modified_on  TIMESTAMPTZ NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_ai_model_tiers_created_by ON ai_model_tiers (created_by);
CREATE INDEX IF NOT EXISTS ix_ai_model_tiers_modified_by ON ai_model_tiers (modified_by);
";

const M0026_DOWN_DDL: &str = r"
DROP TABLE IF EXISTS ai_model_tiers;
";
