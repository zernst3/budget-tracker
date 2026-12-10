//! `SeaORM` [`AccountSnapshotRepository`] implementation (`REPO-1`): the daily
//! account value snapshots (m0024).

use async_trait::async_trait;
use chrono::NaiveDate;
use sea_orm::sea_query::{Expr, OnConflict, Query};
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
};

use budget_domain::RepositoryError;
use budget_domain::account_snapshot::{AccountSnapshotRepository, AccountValueSnapshot};
use budget_domain::ids::UserId;

use budget_entities::account_value_snapshots as e;
use budget_mappers::account_value_snapshots as mapper;

use crate::error::map_db_err;

/// `SeaORM`-backed [`AccountSnapshotRepository`].
pub struct PostgresAccountSnapshotRepository {
    db: DatabaseConnection,
}

impl PostgresAccountSnapshotRepository {
    /// Build the repository over a connection pool.
    #[must_use]
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

#[async_trait]
impl AccountSnapshotRepository for PostgresAccountSnapshotRepository {
    async fn insert_missing(
        &self,
        snapshots: &[AccountValueSnapshot],
    ) -> Result<u64, RepositoryError> {
        if snapshots.is_empty() {
            return Ok(0);
        }
        // One statement for every account; the UNIQUE (user_id, account_label,
        // snapshot_date) index makes a second save the same day a no-op
        // (ON CONFLICT DO NOTHING), so concurrent or repeated calls are safe.
        let on_conflict = OnConflict::columns([
            e::Column::UserId,
            e::Column::AccountLabel,
            e::Column::SnapshotDate,
        ])
        .do_nothing()
        .to_owned();
        let inserted = e::Entity::insert_many(snapshots.iter().map(mapper::domain_to_active_model))
            .on_conflict(on_conflict)
            .exec_without_returning(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(inserted)
    }

    async fn any_on(&self, user_id: UserId, date: NaiveDate) -> Result<bool, RepositoryError> {
        // Served by the UNIQUE (user_id, account_label, snapshot_date) index.
        let n = e::Entity::find()
            .filter(e::Column::UserId.eq(user_id.value()))
            .filter(e::Column::SnapshotDate.eq(date))
            .count(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(n > 0)
    }

    async fn list_since(
        &self,
        user_id: UserId,
        since: NaiveDate,
    ) -> Result<Vec<AccountValueSnapshot>, RepositoryError> {
        let models = e::Entity::find()
            .filter(e::Column::UserId.eq(user_id.value()))
            .filter(e::Column::SnapshotDate.gte(since))
            .order_by_asc(e::Column::SnapshotDate)
            .order_by_asc(e::Column::AccountLabel)
            .all(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(models.into_iter().map(mapper::model_to_domain).collect())
    }

    async fn latest_day(
        &self,
        user_id: UserId,
    ) -> Result<Vec<AccountValueSnapshot>, RepositoryError> {
        // One statement: `snapshot_date = (SELECT max(snapshot_date) ... )`,
        // both halves served by the UNIQUE (user_id, account_label,
        // snapshot_date) index (SQL-DB-INDEX-2).
        let latest = Query::select()
            .expr(Expr::col(e::Column::SnapshotDate).max())
            .from(e::Entity)
            .and_where(Expr::col(e::Column::UserId).eq(user_id.value()))
            .to_owned();
        let models = e::Entity::find()
            .filter(e::Column::UserId.eq(user_id.value()))
            .filter(e::Column::SnapshotDate.in_subquery(latest))
            .order_by_asc(e::Column::AccountLabel)
            .all(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(models.into_iter().map(mapper::model_to_domain).collect())
    }
}
