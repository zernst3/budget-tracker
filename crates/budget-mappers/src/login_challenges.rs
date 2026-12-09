//! Mapper: `budget-entities::login_challenges::Model` ↔
//! `budget-domain::login_code::LoginChallenge`. Total in both directions: the
//! row carries no validated newtype.

use chrono::Utc;
use sea_orm::ActiveValue::Set;

use budget_domain::ids::{LoginChallengeId, UserId};
use budget_domain::login_code::LoginChallenge;

use budget_entities::login_challenges;

/// Row → domain.
#[must_use]
pub fn model_to_domain(m: login_challenges::Model) -> LoginChallenge {
    LoginChallenge {
        id: LoginChallengeId::new(m.id),
        user_id: UserId::new(m.user_id),
        code_hash: m.code_hash,
        created_at: m.created_at.with_timezone(&Utc),
        expires_at: m.expires_at.with_timezone(&Utc),
        attempts: m.attempts,
        consumed_at: m.consumed_at.map(|t| t.with_timezone(&Utc)),
    }
}

/// Domain → `ActiveModel` for insert or update.
#[must_use]
pub fn domain_to_active_model(v: &LoginChallenge) -> login_challenges::ActiveModel {
    login_challenges::ActiveModel {
        id: Set(v.id.value()),
        user_id: Set(v.user_id.value()),
        code_hash: Set(v.code_hash.clone()),
        created_at: Set(v.created_at.into()),
        expires_at: Set(v.expires_at.into()),
        attempts: Set(v.attempts),
        consumed_at: Set(v.consumed_at.map(Into::into)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use chrono::{DateTime, Duration};

    #[test]
    fn a_challenge_round_trips() {
        let now = DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap();
        let mut c = LoginChallenge::issue(UserId::new(uuid::Uuid::new_v4()), "hash".into(), now);
        c.attempts = 2;
        c.consumed_at = Some(now + Duration::minutes(1));
        let active = domain_to_active_model(&c);
        let model = login_challenges::Model {
            id: active.id.clone().unwrap(),
            user_id: active.user_id.clone().unwrap(),
            code_hash: active.code_hash.clone().unwrap(),
            created_at: active.created_at.clone().unwrap(),
            expires_at: active.expires_at.clone().unwrap(),
            attempts: active.attempts.clone().unwrap(),
            consumed_at: active.consumed_at.clone().unwrap(),
        };
        assert_eq!(model_to_domain(model), c);
    }
}
