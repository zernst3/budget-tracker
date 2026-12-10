//! `SeaORM` entity for `retirement_goals` (migration `m0022`).
//!
//! Schema source: `crates/budget-migration/src/m0022_retirement_goals.rs` and
//! `docs/PORTFOLIO_REVIEW_REDESIGN.md` §1. One row per user: `user_id` is the
//! primary key, so the one-row-per-user rule is the PK itself.
//!
//! Every column but the key and the audit timestamps is nullable. Percentages
//! are percent values (`5.5` = 5.5%) in `NUMERIC(7,3)`; money is
//! `NUMERIC(18,2)` (`BUDGET-MONEY-1`). `withdrawal_rate_*_pct` is the ANNUAL
//! rate of a variable-percentage withdrawal (a share of the balance at the
//! time), never a fixed-dollar rule.
//!
//! The four `low <= high` range checks (`ck_retirement_goals_*`) live at the DB
//! level only (`RUST-ENTITIES-7`); the macro cannot express them.
//!
//! Per `RUST-ENTITIES-4` the `belongs_to User` is declared here and the
//! `has_one RetirementGoals` on `users`.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "retirement_goals")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: Uuid,
    pub birth_year: Option<i32>,
    pub retirement_age_low: Option<i32>,
    pub retirement_age_high: Option<i32>,
    pub target_monthly_spending_low: Option<Decimal>,
    pub target_monthly_spending_high: Option<Decimal>,
    pub spending_base_year: Option<i32>,
    pub inflation_pct: Option<Decimal>,
    pub nominal_return_low_pct: Option<Decimal>,
    pub nominal_return_high_pct: Option<Decimal>,
    pub withdrawal_rate_low_pct: Option<Decimal>,
    pub withdrawal_rate_high_pct: Option<Decimal>,
    pub retirement_tax_rate_pct: Option<Decimal>,
    pub employer_match_text: Option<String>,
    pub employer_match_pct: Option<Decimal>,
    pub employer_match_cap_pct: Option<Decimal>,
    pub include_social_security: Option<bool>,
    pub social_security_monthly: Option<Decimal>,
    pub include_pension: Option<bool>,
    pub pension_monthly: Option<Decimal>,
    pub include_partner_income: Option<bool>,
    pub partner_income_monthly: Option<Decimal>,
    pub target_allocation: Option<String>,
    pub standing_rules: Option<String>,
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
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
