//! `SeaORM` entity for `account_value_snapshots` (migration `m0024`).
//!
//! Schema source: `crates/budget-migration/src/m0024_account_value_snapshots.rs`
//! and `docs/PORTFOLIO_REVIEW_REDESIGN.md` §6. One value per account per day,
//! saved by the app. A system-managed table (`SQL-AUDIT-COLUMNS-1`): only the
//! domain timestamp `captured_at`.
//!
//! `account_label` is the key the app knows every account by; `account_id` is
//! a nullable FK to `accounts`, set when the label resolves to an account row.
//!
//! DB-level only (`RUST-ENTITIES-7`): the UNIQUE `(user_id, account_label,
//! snapshot_date)` index (one snapshot per account per day) and the
//! `account_id` index.
//!
//! Per `RUST-ENTITIES-4` the `belongs_to` relations are declared here and the
//! reverse `has_many` on `accounts` and `users`.

use sea_orm::entity::prelude::*;

/// How far a snapshot's value can be trusted (pg-enum `account_value_basis`,
/// `RUST-ENTITIES-12`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
#[sea_orm(
    rs_type = "String",
    db_type = "Enum",
    enum_name = "account_value_basis"
)]
pub enum AccountValueBasis {
    #[sea_orm(string_value = "reported")]
    Reported,
    #[sea_orm(string_value = "estimated")]
    Estimated,
    #[sea_orm(string_value = "partial")]
    Partial,
}

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "account_value_snapshots")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid,
    pub account_id: Option<Uuid>,
    pub account_label: String,
    pub snapshot_date: Date,
    /// Holdings at market value plus the account's cash. `NUMERIC(18,2)`.
    pub value: Decimal,
    pub value_basis: AccountValueBasis,
    pub captured_at: DateTimeWithTimeZone,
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
    #[sea_orm(
        belongs_to = "super::accounts::Entity",
        from = "Column::AccountId",
        to = "super::accounts::Column::Id",
        on_update = "NoAction",
        on_delete = "SetNull"
    )]
    Account,
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl Related<super::accounts::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Account.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
