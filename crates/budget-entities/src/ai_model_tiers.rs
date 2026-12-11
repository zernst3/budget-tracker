//! `SeaORM` entity for `ai_model_tiers` (migration `m0026`).
//!
//! Schema source: `crates/budget-migration/src/m0026_ai_model_tiers.rs`. One
//! row per tier (`pro`, `flash`, `lite`); the tier CHECK lives at the DB level
//! only (`RUST-ENTITIES-7`). Admin-curated audit columns
//! (`SQL-AUDIT-COLUMNS-1`).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "ai_model_tiers")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub tier: String,
    pub model_id: String,
    pub display_name: Option<String>,
    pub created_by: Uuid,
    pub created_on: DateTimeWithTimeZone,
    pub modified_by: Uuid,
    pub modified_on: DateTimeWithTimeZone,
}

/// Both audit FKs point at `users`. No `Related` impl: two relations to the
/// same entity would make it ambiguous, and nothing joins through them.
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::CreatedBy",
        to = "super::users::Column::Id",
        on_update = "NoAction",
        on_delete = "Cascade"
    )]
    CreatedBy,
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::ModifiedBy",
        to = "super::users::Column::Id",
        on_update = "NoAction",
        on_delete = "Cascade"
    )]
    ModifiedBy,
}

impl ActiveModelBehavior for ActiveModel {}
