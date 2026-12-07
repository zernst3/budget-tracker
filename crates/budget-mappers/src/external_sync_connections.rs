//! `SeaORM` Model <-> domain mapper for `external_sync_connections` (`RUST-MAPPER-1`,
//! `ARCH-UTC-TIMESTAMPS-1`, `BUDGET-MONEY-1`).

use budget_domain::{
    ExternalConnectionStatus, ExternalSyncConnection, ExternalSyncConnectionId,
    ExternalSyncProvider, Money, UserId,
};
use budget_entities::external_sync_connections::{ActiveModel, Model};
use chrono::Utc;
use sea_orm::ActiveValue::Set;

use crate::MapperError;

/// Convert a stored `SeaORM` row into a domain [`ExternalSyncConnection`].
///
/// # Errors
/// Returns [`MapperError::InvalidStoredValue`] if `provider` is unrecognized.
pub fn model_to_domain(m: Model) -> Result<ExternalSyncConnection, MapperError> {
    let provider = ExternalSyncProvider::from_wire(&m.provider).ok_or_else(|| {
        MapperError::InvalidStoredValue {
            field: "provider",
            reason: format!("unrecognized external sync provider '{}'", m.provider),
        }
    })?;
    Ok(ExternalSyncConnection {
        id: ExternalSyncConnectionId::from(m.id),
        user_id: UserId::from(m.user_id),
        provider,
        external_account_id: m.external_account_id,
        institution_name: m.institution_name,
        account_label: m.account_label,
        account_type: m.account_type,
        status: ExternalConnectionStatus::from_provider_status(&m.status),
        reported_balance: m.reported_balance.map(Money::from_decimal),
        last_synced_at: m.last_synced_at.map(|ts| ts.with_timezone(&Utc)),
        last_checked_at: m.last_checked_at.with_timezone(&Utc),
        error_message: m.error_message,
    })
}

/// Convert a domain [`ExternalSyncConnection`] into a `SeaORM` [`ActiveModel`].
#[must_use]
pub fn domain_to_active_model(v: &ExternalSyncConnection) -> ActiveModel {
    ActiveModel {
        id: Set(v.id.value()),
        user_id: Set(v.user_id.value()),
        provider: Set(v.provider.as_str().to_owned()),
        external_account_id: Set(v.external_account_id.clone()),
        institution_name: Set(v.institution_name.clone()),
        account_label: Set(v.account_label.clone()),
        account_type: Set(v.account_type.clone()),
        status: Set(v.status.as_str().to_owned()),
        reported_balance: Set(v.reported_balance.map(|m| m.as_decimal())),
        last_synced_at: Set(v.last_synced_at.map(Into::into)),
        last_checked_at: Set(v.last_checked_at.into()),
        error_message: Set(v.error_message.clone()),
    }
}
