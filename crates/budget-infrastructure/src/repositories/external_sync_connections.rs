//! `SeaORM`-backed [`ExternalSyncConnectionRepository`] (`ARCH-REPO-PER-AGGREGATE-1`,
//! `SQL-DB-NPLUSONE-1`, `ARCH-EXPLICIT-TX-1`).

use async_trait::async_trait;
use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};

use budget_domain::{
    ExternalSyncConnection, ExternalSyncConnectionRepository, RepositoryError, UnitOfWork, UserId,
};
use budget_entities::external_sync_connections;
use budget_mappers::external_sync_connections as mapper;

use crate::conn::with_conn;
use crate::error::map_db_err;
use crate::repositories::map_read;

/// `SeaORM`-backed repository for `external_sync_connections`.
pub struct PostgresExternalSyncConnectionRepository {
    db: DatabaseConnection,
}

impl PostgresExternalSyncConnectionRepository {
    /// Construct over a live `SeaORM` connection pool.
    #[must_use]
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

#[async_trait]
impl ExternalSyncConnectionRepository for PostgresExternalSyncConnectionRepository {
    async fn list_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Vec<ExternalSyncConnection>, RepositoryError> {
        let rows = external_sync_connections::Entity::find()
            .filter(external_sync_connections::Column::UserId.eq(user_id.value()))
            .order_by_asc(external_sync_connections::Column::InstitutionName)
            .order_by_asc(external_sync_connections::Column::AccountLabel)
            .all(&self.db)
            .await
            .map_err(map_db_err)?;
        rows.into_iter()
            .map(|m| mapper::model_to_domain(m).map_err(map_read))
            .collect()
    }

    async fn upsert_many(
        &self,
        connections: &[ExternalSyncConnection],
        uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        if connections.is_empty() {
            return Ok(());
        }
        let models: Vec<external_sync_connections::ActiveModel> = connections
            .iter()
            .map(mapper::domain_to_active_model)
            .collect();
        let on_conflict = OnConflict::columns([
            external_sync_connections::Column::UserId,
            external_sync_connections::Column::Provider,
            external_sync_connections::Column::ExternalAccountId,
        ])
        .update_columns([
            external_sync_connections::Column::InstitutionName,
            external_sync_connections::Column::AccountLabel,
            external_sync_connections::Column::AccountType,
            external_sync_connections::Column::Status,
            external_sync_connections::Column::ReportedBalance,
            external_sync_connections::Column::LastSyncedAt,
            external_sync_connections::Column::LastCheckedAt,
            external_sync_connections::Column::ErrorMessage,
        ])
        .to_owned();

        with_conn(&self.db, uow, |conn| {
            Box::pin(async move {
                external_sync_connections::Entity::insert_many(models)
                    .on_conflict(on_conflict)
                    .exec(conn)
                    .await
                    .map(|_| ())
                    .map_err(map_db_err)
            })
        })
        .await
    }
}
