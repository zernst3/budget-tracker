//! `SeaORM` implementations of the retirement-goals stores (`REPO-1`):
//! [`RetirementGoalsRepository`] (m0022) and
//! [`InvestmentAccountProfileRepository`] (m0023).

use async_trait::async_trait;
use chrono::Utc;
use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};

use budget_domain::RepositoryError;
use budget_domain::ids::UserId;
use budget_domain::retirement::{
    InvestmentAccountProfile, InvestmentAccountProfileRepository, RetirementGoals,
    RetirementGoalsRepository,
};

use budget_entities::{investment_account_profiles, retirement_goals};
use budget_mappers::investment_account_profiles as profile_mapper;
use budget_mappers::retirement_goals as goals_mapper;

use crate::error::map_db_err;
use crate::upsert::upsert;

/// `SeaORM`-backed [`RetirementGoalsRepository`].
pub struct PostgresRetirementGoalsRepository {
    db: DatabaseConnection,
}

impl PostgresRetirementGoalsRepository {
    /// Build the repository over a connection pool.
    #[must_use]
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

#[async_trait]
impl RetirementGoalsRepository for PostgresRetirementGoalsRepository {
    async fn find(&self, user_id: UserId) -> Result<Option<RetirementGoals>, RepositoryError> {
        let model = retirement_goals::Entity::find_by_id(user_id.value())
            .one(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(model.map(goals_mapper::model_to_domain))
    }

    async fn save(&self, goals: &RetirementGoals) -> Result<(), RepositoryError> {
        // `user_id` is the primary key, so the shared PK upsert is exactly
        // "one row per user".
        upsert::<retirement_goals::Entity, _, _>(
            &self.db,
            goals_mapper::domain_to_active_model(goals),
        )
        .await
    }
}

/// `SeaORM`-backed [`InvestmentAccountProfileRepository`].
pub struct PostgresInvestmentAccountProfileRepository {
    db: DatabaseConnection,
}

impl PostgresInvestmentAccountProfileRepository {
    /// Build the repository over a connection pool.
    #[must_use]
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }
}

#[async_trait]
impl InvestmentAccountProfileRepository for PostgresInvestmentAccountProfileRepository {
    async fn list_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Vec<InvestmentAccountProfile>, RepositoryError> {
        // Served by ix_investment_account_profiles_user_id (m0023).
        let models = investment_account_profiles::Entity::find()
            .filter(investment_account_profiles::Column::UserId.eq(user_id.value()))
            .order_by_asc(investment_account_profiles::Column::CreatedAt)
            .all(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(models
            .into_iter()
            .map(profile_mapper::model_to_domain)
            .collect())
    }

    async fn save(&self, profile: &InvestmentAccountProfile) -> Result<(), RepositoryError> {
        use investment_account_profiles::Column as C;
        // One profile per account: the conflict target is the UNIQUE
        // account_id (m0023), so a second save for the same account updates
        // the existing row and keeps its id and created_at.
        let mut on_conflict = OnConflict::column(C::AccountId);
        on_conflict.update_columns([
            C::Kind,
            C::AccessAge,
            C::RuleOf55Eligible,
            C::Notes,
            C::UpdatedAt,
        ]);
        let mut active = profile_mapper::domain_to_active_model(profile);
        active.updated_at = sea_orm::ActiveValue::Set(Utc::now().fixed_offset());
        investment_account_profiles::Entity::insert(active)
            .on_conflict(on_conflict)
            .exec_without_returning(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(())
    }
}
