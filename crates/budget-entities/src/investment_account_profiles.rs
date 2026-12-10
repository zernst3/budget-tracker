//! `SeaORM` entity for `investment_account_profiles` (migration `m0023`).
//!
//! Schema source: `crates/budget-migration/src/m0023_investment_account_profiles.rs`
//! and `docs/PORTFOLIO_REVIEW_REDESIGN.md` §3. One row per account, keyed to
//! `accounts.id` by a real foreign key.
//!
//! DB-level only (`RUST-ENTITIES-7`): the UNIQUE index on `account_id`
//! (`ux_investment_account_profiles_account`, one profile per account), the
//! `user_id` index, and the `access_age` range check.
//!
//! Per `RUST-ENTITIES-4` the `belongs_to` relations are declared here and the
//! reverse `has_one` / `has_many` on `accounts` and `users`.

use sea_orm::entity::prelude::*;

/// What kind of account this is for retirement purposes (pg-enum
/// `investment_account_kind`, `RUST-ENTITIES-12`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
#[sea_orm(
    rs_type = "String",
    db_type = "Enum",
    enum_name = "investment_account_kind"
)]
pub enum InvestmentAccountKind {
    #[sea_orm(string_value = "taxable")]
    Taxable,
    #[sea_orm(string_value = "traditional_401k")]
    Traditional401k,
    #[sea_orm(string_value = "traditional_ira")]
    TraditionalIra,
    #[sea_orm(string_value = "roth_401k")]
    Roth401k,
    #[sea_orm(string_value = "roth_ira")]
    RothIra,
    #[sea_orm(string_value = "hsa")]
    Hsa,
    #[sea_orm(string_value = "other")]
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "investment_account_profiles")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid,
    pub account_id: Uuid,
    pub kind: Option<InvestmentAccountKind>,
    /// Age the money becomes usable, `NUMERIC(4,1)` (e.g. 59.5).
    pub access_age: Option<Decimal>,
    pub rule_of_55_eligible: Option<bool>,
    pub notes: Option<String>,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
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
        on_delete = "Cascade"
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
