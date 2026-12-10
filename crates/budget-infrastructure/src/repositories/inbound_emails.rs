//! `SeaORM` [`InboundEmailRepository`] implementation (`REPO-1`): the record
//! of every forwarded email received (`budget_domain::inbound_email`).

use async_trait::async_trait;
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
};

use budget_domain::RepositoryError;
use budget_domain::ids::{InboundEmailId, UserId};
use budget_domain::inbound_email::{InboundEmail, InboundEmailRepository};

use budget_entities::inbound_emails;
use budget_mappers::inbound_emails as mapper;

use crate::error::map_db_err;
use crate::upsert::upsert;

/// `SeaORM`-backed [`InboundEmailRepository`].
pub struct PostgresInboundEmailRepository {
    db: DatabaseConnection,
}

impl PostgresInboundEmailRepository {
    /// Build the repository over a connection pool.
    #[must_use]
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

#[async_trait]
impl InboundEmailRepository for PostgresInboundEmailRepository {
    async fn find_by_message_id(
        &self,
        user_id: UserId,
        message_id: &str,
    ) -> Result<Option<InboundEmail>, RepositoryError> {
        let model = inbound_emails::Entity::find()
            .filter(inbound_emails::Column::UserId.eq(user_id.value()))
            .filter(inbound_emails::Column::MessageId.eq(message_id))
            .one(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(model.map(mapper::model_to_domain))
    }

    async fn token_used(&self, mailgun_token: &str) -> Result<bool, RepositoryError> {
        let n = inbound_emails::Entity::find()
            .filter(inbound_emails::Column::MailgunToken.eq(mailgun_token))
            .count(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(n > 0)
    }

    async fn save(&self, email: &InboundEmail) -> Result<(), RepositoryError> {
        let active = mapper::domain_to_active_model(email);
        upsert::<inbound_emails::Entity, _, _>(&self.db, active).await
    }

    async fn list_open_reviews(
        &self,
        user_id: UserId,
    ) -> Result<Vec<InboundEmail>, RepositoryError> {
        // Served by the partial index ix_inbound_emails_open_review (m0020).
        let models = inbound_emails::Entity::find()
            .filter(inbound_emails::Column::UserId.eq(user_id.value()))
            .filter(
                inbound_emails::Column::Outcome
                    .eq(inbound_emails::InboundEmailOutcome::NeedsReview),
            )
            .filter(inbound_emails::Column::ReviewedAt.is_null())
            .order_by_asc(inbound_emails::Column::ReceivedAt)
            .all(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(models.into_iter().map(mapper::model_to_domain).collect())
    }

    async fn find(
        &self,
        user_id: UserId,
        id: InboundEmailId,
    ) -> Result<Option<InboundEmail>, RepositoryError> {
        let model = inbound_emails::Entity::find_by_id(id.value())
            .filter(inbound_emails::Column::UserId.eq(user_id.value()))
            .one(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(model.map(mapper::model_to_domain))
    }
}
