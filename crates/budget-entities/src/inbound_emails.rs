//! `inbound_emails` — one forwarded email received (`m0020`,
//! `budget_domain::inbound_email`). Never holds the email body.

use sea_orm::entity::prelude::*;

/// What a forwarded email was (pg-enum `inbound_email_kind`, `RUST-ENTITIES-12`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
#[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "inbound_email_kind")]
pub enum InboundEmailKind {
    #[sea_orm(string_value = "order")]
    Order,
    #[sea_orm(string_value = "shipment")]
    Shipment,
    #[sea_orm(string_value = "cancellation")]
    Cancellation,
    #[sea_orm(string_value = "refund")]
    Refund,
    #[sea_orm(string_value = "forwarding_confirmation")]
    ForwardingConfirmation,
    #[sea_orm(string_value = "other")]
    Other,
}

/// What the app did with it (pg-enum `inbound_email_outcome`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
#[sea_orm(
    rs_type = "String",
    db_type = "Enum",
    enum_name = "inbound_email_outcome"
)]
pub enum InboundEmailOutcome {
    #[sea_orm(string_value = "applied")]
    Applied,
    #[sea_orm(string_value = "already_applied")]
    AlreadyApplied,
    #[sea_orm(string_value = "ignored")]
    Ignored,
    #[sea_orm(string_value = "needs_review")]
    NeedsReview,
}

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "inbound_emails")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid,
    pub message_id: String,
    pub mailgun_token: String,
    pub received_at: DateTimeWithTimeZone,
    pub sender: String,
    pub subject: String,
    pub kind: InboundEmailKind,
    pub outcome: InboundEmailOutcome,
    pub order_number: Option<String>,
    pub transaction_id: Option<Uuid>,
    pub detail: Option<String>,
    pub reviewed_at: Option<DateTimeWithTimeZone>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::UserId",
        to = "super::users::Column::Id",
        on_delete = "Cascade"
    )]
    User,
    #[sea_orm(
        belongs_to = "super::transactions::Entity",
        from = "Column::TransactionId",
        to = "super::transactions::Column::Id",
        on_delete = "SetNull"
    )]
    Transaction,
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::User.def()
    }
}

impl Related<super::transactions::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Transaction.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
