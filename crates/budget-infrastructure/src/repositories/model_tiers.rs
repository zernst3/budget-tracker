//! `SeaORM`-backed [`ModelTierRepository`] over `ai_model_tiers` (m0026,
//! backlog item 29): the owner's Gemini model pick per tier.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveValue::Set, DatabaseConnection, EntityTrait};

use budget_domain::RepositoryError;
use budget_domain::ai_models::{ModelTier, ModelTierRepository, TierPick};
use budget_domain::ids::UserId;
use budget_entities::ai_model_tiers;

use crate::error::map_db_err;

/// `SeaORM`-backed [`ModelTierRepository`].
pub struct PostgresModelTierRepository {
    db: DatabaseConnection,
}

impl PostgresModelTierRepository {
    /// Build the repository over a connection pool.
    #[must_use]
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

/// A stored row to the domain pick; a tier name outside the CHECK is a
/// corrupt row, surfaced as an error rather than dropped.
fn model_to_pick(m: ai_model_tiers::Model) -> Result<TierPick, RepositoryError> {
    let tier = ModelTier::parse(&m.tier)
        .ok_or_else(|| RepositoryError::Database(format!("unknown model tier '{}'", m.tier)))?;
    Ok(TierPick {
        tier,
        model_id: m.model_id,
        display_name: m.display_name,
        modified_on: m.modified_on.with_timezone(&Utc),
    })
}

#[async_trait]
impl ModelTierRepository for PostgresModelTierRepository {
    async fn list(&self) -> Result<Vec<TierPick>, RepositoryError> {
        ai_model_tiers::Entity::find()
            .all(&self.db)
            .await
            .map_err(map_db_err)?
            .into_iter()
            .map(model_to_pick)
            .collect()
    }

    async fn set(
        &self,
        tier: ModelTier,
        model_id: &str,
        display_name: Option<&str>,
        by: UserId,
        now: DateTime<Utc>,
    ) -> Result<(), RepositoryError> {
        let row = ai_model_tiers::ActiveModel {
            tier: Set(tier.as_str().to_owned()),
            model_id: Set(model_id.to_owned()),
            display_name: Set(display_name.map(str::to_owned)),
            created_by: Set(by.value()),
            created_on: Set(now.into()),
            modified_by: Set(by.value()),
            modified_on: Set(now.into()),
        };
        // Replace the tier's pick; the created_* pair keeps the first pick.
        ai_model_tiers::Entity::insert(row)
            .on_conflict(
                OnConflict::column(ai_model_tiers::Column::Tier)
                    .update_columns([
                        ai_model_tiers::Column::ModelId,
                        ai_model_tiers::Column::DisplayName,
                        ai_model_tiers::Column::ModifiedBy,
                        ai_model_tiers::Column::ModifiedOn,
                    ])
                    .to_owned(),
            )
            .exec(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use sea_orm::{DatabaseBackend, MockDatabase};

    fn row(tier: &str) -> ai_model_tiers::Model {
        let now = Utc::now();
        ai_model_tiers::Model {
            tier: tier.to_owned(),
            model_id: "gemini-4-carbon".to_owned(),
            display_name: Some("Gemini 4 Carbon".to_owned()),
            created_by: uuid::Uuid::new_v4(),
            created_on: now.into(),
            modified_by: uuid::Uuid::new_v4(),
            modified_on: now.into(),
        }
    }

    #[tokio::test]
    async fn list_maps_rows_and_rejects_an_unknown_tier() {
        let db = MockDatabase::new(DatabaseBackend::Postgres)
            .append_query_results([vec![row("pro")], vec![row("ultra")]])
            .into_connection();
        let repo = PostgresModelTierRepository::new(db);
        let picks = repo.list().await.unwrap();
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].tier, ModelTier::Pro);
        assert_eq!(picks[0].model_id, "gemini-4-carbon");
        assert!(repo.list().await.is_err());
    }
}
