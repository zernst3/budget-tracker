//! `SeaORM` entity for `external_sync_connections`.
//!
//! Schema source: `crates/budget-migration/src/m0010_external_sync_health.rs`.
//!
//! Constraints enforced in Postgres by m0010 (`RUST-ENTITIES-7`):
//! - `UNIQUE (user_id, provider, external_account_id)`
//! - `INDEX (user_id)` and `INDEX (user_id, provider)`
//! - `FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE`
//!
//! Pure persistence model — NO serde derives (`RUST-ENTITIES-2`); monetary
//! balance column uses `rust_decimal::Decimal` (`BUDGET-MONEY-1`).

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "external_sync_connections")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid,
    pub provider: String,
    pub external_account_id: String,
    pub institution_name: String,
    pub account_label: String,
    pub account_type: String,
    pub status: String,
    pub reported_balance: Option<Decimal>,
    pub last_synced_at: Option<DateTimeWithTimeZone>,
    pub last_checked_at: DateTimeWithTimeZone,
    pub error_message: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::UserId",
        to = "super::users::Column::Id",
        on_update = "NoAction",
        on_delete = "Cascade"
    )]
    User,
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
