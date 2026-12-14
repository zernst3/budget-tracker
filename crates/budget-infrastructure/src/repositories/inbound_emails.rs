//! `SeaORM` [`InboundEmailRepository`] implementation (`REPO-1`): the record
//! of every forwarded email received (`budget_domain::inbound_email`).
//!
//! A row is saved as `received`, claimed by exactly one worker with a single
//! atomic UPDATE, and finished (`done`, outcome set, email text cleared) in one
//! statement (m0027). Nothing here polls: every method answers one call.

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseConnection,
    EntityTrait, FromQueryResult, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Statement,
};

use budget_domain::RepositoryError;
use budget_domain::ids::{InboundEmailId, TransactionId, UserId};
use budget_domain::inbound_email::{
    ClaimedEmail, EmailFinish, InboundEmail, InboundEmailOutcome, InboundEmailRepository,
    InboundEmailStatus, InsertReceived, NewInboundEmail, UnfinishedEmail, UnreadEmailSummary,
};

use budget_entities::inbound_emails;
use budget_mappers::inbound_emails as mapper;

use crate::error::map_db_err;

/// The atomic claim (`RUST-SEAORM-RAW-SQL-ESCAPE-1`): a conditional UPDATE with
/// RETURNING cannot be written with the typed builder. Mirrors `inbound_emails`
/// as extended by m0027. `$1` id, `$2` now, `$3` lease in seconds. Zero rows
/// means another worker holds the row (or it is done).
const CLAIM_SQL: &str = "UPDATE inbound_emails \
     SET status = 'reading', \
         claimed_until = $2 + ($3::float8 * interval '1 second'), \
         attempts = attempts + 1 \
     WHERE id = $1 \
       AND (status = 'received' OR (status = 'reading' AND claimed_until < $2)) \
     RETURNING id, user_id, message_id, received_at, subject, from_address, \
               email_text, email_date, attempts";

/// The finish (`RUST-SEAORM-RAW-SQL-ESCAPE-1`): the pg-enum casts for `kind` and
/// `outcome` are written in SQL. Mirrors m0020 + m0027 + m0028; clears the
/// email text in the same statement (`ck_inbound_emails_done_no_body`).
const FINISH_SQL: &str = "UPDATE inbound_emails \
     SET status = 'done', kind = $2::inbound_email_kind, \
         outcome = $3::inbound_email_outcome, order_number = $4, \
         transaction_id = $5, detail = $6, suggested_amount = $7, \
         email_text = NULL, from_address = NULL, \
         claimed_until = NULL, next_attempt_at = NULL \
     WHERE id = $1 AND status <> 'done'";

/// Mark an open review row as confirmed (`RUST-SEAORM-RAW-SQL-ESCAPE-1`):
/// updates the pg-enum `outcome`, `transaction_id`, and `reviewed_at` in one
/// conditional statement so double-confirming cannot overwrite a resolved row.
const RESOLVE_REVIEW_SQL: &str = "UPDATE inbound_emails \
     SET outcome = $3::inbound_email_outcome, \
         transaction_id = $4, \
         reviewed_at = $5 \
     WHERE id = $1 AND user_id = $2 \
       AND status = 'done' \
       AND outcome = 'needs_review'::inbound_email_outcome \
       AND reviewed_at IS NULL";

/// The claimed row's columns (private infra row, converted to the domain
/// projection at the boundary, `RUST-SEAORM-PROJECTION-TYPES-1`).
#[derive(Debug, FromQueryResult)]
struct ClaimRow {
    id: uuid::Uuid,
    user_id: uuid::Uuid,
    message_id: String,
    received_at: DateTime<chrono::FixedOffset>,
    subject: String,
    from_address: Option<String>,
    email_text: Option<String>,
    email_date: Option<chrono::NaiveDate>,
    attempts: i32,
}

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
    async fn message_recorded(
        &self,
        user_id: UserId,
        message_id: &str,
    ) -> Result<bool, RepositoryError> {
        let n = inbound_emails::Entity::find()
            .filter(inbound_emails::Column::UserId.eq(user_id.value()))
            .filter(inbound_emails::Column::MessageId.eq(message_id))
            .count(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(n > 0)
    }

    async fn insert_received(
        &self,
        email: &NewInboundEmail,
    ) -> Result<InsertReceived, RepositoryError> {
        let row = inbound_emails::ActiveModel {
            id: Set(email.id.value()),
            user_id: Set(email.user_id.value()),
            message_id: Set(email.message_id.clone()),
            mailgun_token: Set(email.mailgun_token.clone()),
            received_at: Set(email.received_at.into()),
            sender: Set(email.sender.clone()),
            subject: Set(email.subject.clone()),
            kind: Set(None),
            outcome: Set(None),
            order_number: Set(None),
            transaction_id: Set(None),
            detail: Set(None),
            reviewed_at: Set(None),
            status: Set("received".to_owned()),
            attempts: Set(0),
            next_attempt_at: Set(None),
            claimed_until: Set(None),
            last_error: Set(None),
            from_address: Set(Some(email.from_address.clone())),
            email_text: Set(Some(email.email_text.clone())),
            email_date: Set(Some(email.email_date)),
            suggested_amount: Set(None),
        };
        match inbound_emails::Entity::insert(row)
            .exec_without_returning(&self.db)
            .await
            .map_err(map_db_err)
        {
            Ok(_) => Ok(InsertReceived::Inserted),
            Err(RepositoryError::UniqueViolation(why)) => {
                // Both unique indexes can fire for one identical re-delivery,
                // and Postgres does not say which it reports first. If the
                // email is recorded, it is a duplicate message whatever the
                // token says; only a new email with a used token is a replay.
                if self
                    .message_recorded(email.user_id, &email.message_id)
                    .await?
                {
                    Ok(InsertReceived::DuplicateMessage)
                } else if why.contains("ux_inbound_emails_mailgun_token") {
                    Ok(InsertReceived::DuplicateToken)
                } else {
                    Err(RepositoryError::UniqueViolation(why))
                }
            }
            Err(other) => Err(other),
        }
    }

    async fn claim(
        &self,
        id: InboundEmailId,
        now: DateTime<Utc>,
        lease: Duration,
    ) -> Result<Option<ClaimedEmail>, RepositoryError> {
        let stmt = Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            CLAIM_SQL,
            [
                id.value().into(),
                now.into(),
                // Whole seconds are far below f64's exact range.
                #[allow(clippy::cast_precision_loss)]
                (lease.num_seconds() as f64).into(),
            ],
        );
        let Some(row) = ClaimRow::find_by_statement(stmt)
            .one(&self.db)
            .await
            .map_err(map_db_err)?
        else {
            return Ok(None);
        };
        let (Some(from_address), Some(email_text), Some(email_date)) =
            (row.from_address, row.email_text, row.email_date)
        else {
            return Err(RepositoryError::Database(format!(
                "inbound email {} is not done but holds no email text",
                row.id
            )));
        };
        Ok(Some(ClaimedEmail {
            id: InboundEmailId::new(row.id),
            user_id: UserId::new(row.user_id),
            message_id: row.message_id,
            received_at: row.received_at.with_timezone(&Utc),
            subject: row.subject,
            from_address,
            email_text,
            email_date,
            attempts: row.attempts,
        }))
    }

    async fn release_for_retry(
        &self,
        id: InboundEmailId,
        next_attempt_at: DateTime<Utc>,
        last_error: &str,
    ) -> Result<(), RepositoryError> {
        inbound_emails::Entity::update_many()
            .col_expr(inbound_emails::Column::Status, Expr::value("received"))
            .col_expr(
                inbound_emails::Column::ClaimedUntil,
                Expr::value(None::<DateTime<Utc>>),
            )
            .col_expr(
                inbound_emails::Column::NextAttemptAt,
                Expr::value(next_attempt_at),
            )
            .col_expr(inbound_emails::Column::LastError, Expr::value(last_error))
            .filter(inbound_emails::Column::Id.eq(id.value()))
            .filter(inbound_emails::Column::Status.eq("reading"))
            .exec(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(())
    }

    async fn finish(
        &self,
        id: InboundEmailId,
        finish: &EmailFinish,
    ) -> Result<(), RepositoryError> {
        let stmt = Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            FINISH_SQL,
            [
                id.value().into(),
                mapper::kind_label(finish.kind).into(),
                mapper::outcome_label(finish.outcome).into(),
                finish.order_number.clone().into(),
                finish.transaction_id.map(|t| t.value()).into(),
                finish.detail.clone().into(),
                finish.suggested_amount.map(|m| m.as_decimal()).into(),
            ],
        );
        self.db.execute(stmt).await.map_err(map_db_err)?;
        Ok(())
    }

    async fn list_unfinished(&self) -> Result<Vec<UnfinishedEmail>, RepositoryError> {
        // Served by the partial index ix_inbound_emails_unfinished (m0027).
        let rows: Vec<(
            uuid::Uuid,
            String,
            Option<chrono::DateTime<chrono::FixedOffset>>,
            Option<chrono::DateTime<chrono::FixedOffset>>,
        )> = inbound_emails::Entity::find()
            .select_only()
            .columns([
                inbound_emails::Column::Id,
                inbound_emails::Column::Status,
                inbound_emails::Column::NextAttemptAt,
                inbound_emails::Column::ClaimedUntil,
            ])
            .filter(inbound_emails::Column::Status.ne("done"))
            .order_by_asc(inbound_emails::Column::ReceivedAt)
            .into_tuple()
            .all(&self.db)
            .await
            .map_err(map_db_err)?;
        rows.into_iter()
            .map(|(id, status, next, until)| {
                let status = mapper::status_from_label(&status)
                    .filter(|s| *s != InboundEmailStatus::Done)
                    .ok_or_else(|| {
                        RepositoryError::Database(format!(
                            "unknown inbound email status '{status}'"
                        ))
                    })?;
                Ok(UnfinishedEmail {
                    id: InboundEmailId::new(id),
                    status,
                    next_attempt_at: next.map(|t| t.with_timezone(&Utc)),
                    claimed_until: until.map(|t| t.with_timezone(&Utc)),
                })
            })
            .collect()
    }

    async fn list_unread(
        &self,
        user_id: UserId,
    ) -> Result<Vec<UnreadEmailSummary>, RepositoryError> {
        // Only the summary columns: never `email_text` or `from_address`.
        // Served by the partial index ix_inbound_emails_unfinished (m0027).
        let rows: Vec<(
            uuid::Uuid,
            String,
            String,
            i32,
            Option<chrono::DateTime<chrono::FixedOffset>>,
        )> = inbound_emails::Entity::find()
            .select_only()
            .columns([
                inbound_emails::Column::Id,
                inbound_emails::Column::Subject,
                inbound_emails::Column::Status,
                inbound_emails::Column::Attempts,
                inbound_emails::Column::NextAttemptAt,
            ])
            .filter(inbound_emails::Column::UserId.eq(user_id.value()))
            .filter(inbound_emails::Column::Status.ne("done"))
            .order_by_asc(inbound_emails::Column::ReceivedAt)
            .into_tuple()
            .all(&self.db)
            .await
            .map_err(map_db_err)?;
        rows.into_iter()
            .map(|(id, subject, status, attempts, next)| {
                let status = mapper::status_from_label(&status)
                    .filter(|s| *s != InboundEmailStatus::Done)
                    .ok_or_else(|| {
                        RepositoryError::Database(format!(
                            "unknown inbound email status '{status}'"
                        ))
                    })?;
                Ok(UnreadEmailSummary {
                    id: InboundEmailId::new(id),
                    subject,
                    status,
                    attempts,
                    next_attempt_at: next.map(|t| t.with_timezone(&Utc)),
                })
            })
            .collect()
    }

    async fn token_used(&self, mailgun_token: &str) -> Result<bool, RepositoryError> {
        let n = inbound_emails::Entity::find()
            .filter(inbound_emails::Column::MailgunToken.eq(mailgun_token))
            .count(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(n > 0)
    }

    async fn mark_reviewed(
        &self,
        user_id: UserId,
        id: InboundEmailId,
        at: DateTime<Utc>,
    ) -> Result<(), RepositoryError> {
        inbound_emails::Entity::update_many()
            .col_expr(inbound_emails::Column::ReviewedAt, Expr::value(at))
            .filter(inbound_emails::Column::Id.eq(id.value()))
            .filter(inbound_emails::Column::UserId.eq(user_id.value()))
            .filter(inbound_emails::Column::Status.eq("done"))
            .filter(inbound_emails::Column::ReviewedAt.is_null())
            .exec(&self.db)
            .await
            .map_err(map_db_err)?;
        Ok(())
    }

    async fn resolve_review(
        &self,
        user_id: UserId,
        id: InboundEmailId,
        outcome: InboundEmailOutcome,
        transaction_id: TransactionId,
        at: DateTime<Utc>,
    ) -> Result<bool, RepositoryError> {
        let stmt = Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            RESOLVE_REVIEW_SQL,
            [
                id.value().into(),
                user_id.value().into(),
                mapper::outcome_label(outcome).into(),
                transaction_id.value().into(),
                at.into(),
            ],
        );
        let res = self.db.execute(stmt).await.map_err(map_db_err)?;
        Ok(res.rows_affected() > 0)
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
        Ok(models
            .into_iter()
            .filter_map(mapper::model_to_domain)
            .collect())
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
        Ok(model.and_then(mapper::model_to_domain))
    }
}
