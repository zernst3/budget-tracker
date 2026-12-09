//! `SeaORM` [`LoginChallengeRepository`] implementation (`REPO-1`): the
//! emailed sign-in codes (`budget_domain::login_code`).

use async_trait::async_trait;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};

use budget_domain::RepositoryError;
use budget_domain::ids::UserId;
use budget_domain::login_code::{LoginChallenge, LoginChallengeRepository};

use budget_entities::login_challenges;
use budget_mappers::login_challenges as mapper;

use crate::error::map_db_err;
use crate::upsert::upsert;

/// `SeaORM`-backed [`LoginChallengeRepository`].
pub struct PostgresLoginChallengeRepository {
    db: DatabaseConnection,
}

impl PostgresLoginChallengeRepository {
    /// Build the repository over a connection pool.
    #[must_use]
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

#[async_trait]
impl LoginChallengeRepository for PostgresLoginChallengeRepository {
    async fn latest_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Option<LoginChallenge>, RepositoryError> {
        let model = login_challenges::Entity::find()
            .filter(login_challenges::Column::UserId.eq(user_id.value()))
            .order_by_desc(login_challenges::Column::CreatedAt)
            .one(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(model.map(mapper::model_to_domain))
    }

    async fn save(&self, challenge: &LoginChallenge) -> Result<(), RepositoryError> {
        let active = mapper::domain_to_active_model(challenge);
        upsert::<login_challenges::Entity, _, _>(&self.db, active).await
    }
}
