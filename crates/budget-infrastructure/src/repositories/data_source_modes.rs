//! `SeaORM` [`DataSourceModeRepository`] implementation (migration m0015).
//!
//! The two switches live on the `users` row (`ledger_plaid_mode`,
//! `portfolio_plaid_mode`). They are read and written with targeted statements
//! instead of through the `users` entity so the auth-path `User` aggregate (read
//! on every request) does not carry preference fields (`ARCH-STRICT-LAYERING-1`:
//! the SQL still lives only in this infrastructure crate).

use async_trait::async_trait;
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};

use budget_domain::RepositoryError;
use budget_domain::data_source::DataSourceModes;
use budget_domain::ids::UserId;
use budget_domain::repositories::DataSourceModeRepository;

use crate::error::map_db_err;

/// `SeaORM`-backed [`DataSourceModeRepository`].
pub struct PostgresDataSourceModeRepository {
    db: DatabaseConnection,
}

impl PostgresDataSourceModeRepository {
    /// Build the repository over a connection pool.
    #[must_use]
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

#[async_trait]
impl DataSourceModeRepository for PostgresDataSourceModeRepository {
    async fn get(&self, user_id: UserId) -> Result<DataSourceModes, RepositoryError> {
        let stmt = Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT ledger_plaid_mode, portfolio_plaid_mode FROM users WHERE id = $1",
            vec![user_id.value().into()],
        );
        let row = self
            .db
            .query_one(stmt)
            .await
            .map_err(map_db_err)?
            .ok_or(RepositoryError::NotFound)?;
        let ledger_plaid: bool = row.try_get("", "ledger_plaid_mode").map_err(map_db_err)?;
        let portfolio_plaid: bool = row
            .try_get("", "portfolio_plaid_mode")
            .map_err(map_db_err)?;
        Ok(DataSourceModes {
            ledger_plaid,
            portfolio_plaid,
        })
    }

    async fn set(&self, user_id: UserId, modes: DataSourceModes) -> Result<(), RepositoryError> {
        let stmt = Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            // Stamp the Ledger cutover only on a CSV -> Plaid flip (the CASE reads the
            // pre-update `ledger_plaid_mode`), in the home timezone (D2).
            "UPDATE users SET \
               ledger_plaid_since = CASE WHEN $2 AND NOT ledger_plaid_mode \
                 THEN (now() AT TIME ZONE 'America/New_York')::date \
                 ELSE ledger_plaid_since END, \
               ledger_plaid_mode = $2, portfolio_plaid_mode = $3 \
             WHERE id = $1",
            vec![
                user_id.value().into(),
                modes.ledger_plaid.into(),
                modes.portfolio_plaid.into(),
            ],
        );
        let result = self.db.execute(stmt).await.map_err(map_db_err)?;
        if result.rows_affected() == 0 {
            return Err(RepositoryError::NotFound);
        }
        Ok(())
    }

    async fn ledger_plaid_since(
        &self,
        user_id: UserId,
    ) -> Result<Option<chrono::NaiveDate>, RepositoryError> {
        let stmt = Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT ledger_plaid_since FROM users WHERE id = $1",
            vec![user_id.value().into()],
        );
        let row = self
            .db
            .query_one(stmt)
            .await
            .map_err(map_db_err)?
            .ok_or(RepositoryError::NotFound)?;
        row.try_get("", "ledger_plaid_since").map_err(map_db_err)
    }
}
