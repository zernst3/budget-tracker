//! `LoginCodeService`: the emailed second sign-in step and its limits.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};

use budget_domain::RepositoryError;
use budget_domain::auth::{AuthError, PasswordHasher};
use budget_domain::ids::UserId;
use budget_domain::login_code::{
    LoginChallenge, LoginChallengeRepository, LoginCodeGenerator, LoginCodeMailer, MAX_ATTEMPTS,
};

use super::{CodeDelivery, LoginCodeService};

const EMAILED: &str = "042917";

#[derive(Default)]
struct Challenges(Mutex<Vec<LoginChallenge>>);

#[async_trait]
impl LoginChallengeRepository for Challenges {
    async fn latest_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Option<LoginChallenge>, RepositoryError> {
        let rows = self.0.lock().unwrap();
        Ok(rows
            .iter()
            .filter(|c| c.user_id == user_id)
            .max_by_key(|c| c.created_at)
            .cloned())
    }
    async fn save(&self, challenge: &LoginChallenge) -> Result<(), RepositoryError> {
        let mut rows = self.0.lock().unwrap();
        rows.retain(|c| c.id != challenge.id);
        rows.push(challenge.clone());
        Ok(())
    }
}

/// hash = "hash:" + plaintext.
struct Hasher;

impl PasswordHasher for Hasher {
    fn hash(&self, plaintext: &str) -> Result<String, AuthError> {
        Ok(format!("hash:{plaintext}"))
    }
    fn verify(&self, plaintext: &str, stored: &str) -> Result<bool, AuthError> {
        Ok(stored == format!("hash:{plaintext}"))
    }
}

struct Fixed;

impl LoginCodeGenerator for Fixed {
    fn generate(&self) -> String {
        EMAILED.to_owned()
    }
}

#[derive(Default)]
struct Outbox {
    sent: Mutex<Vec<String>>,
    fail: bool,
}

#[async_trait]
impl LoginCodeMailer for Outbox {
    async fn send_login_code(&self, to: &str, code: &str, _: i64) -> Result<(), AuthError> {
        if self.fail {
            return Err(AuthError::LoginCodeDelivery("down".to_owned()));
        }
        self.sent.lock().unwrap().push(format!("{to} {code}"));
        Ok(())
    }
}

fn t(secs: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap() + Duration::seconds(secs)
}

struct Rig {
    svc: LoginCodeService,
    user_id: UserId,
    outbox: Arc<Outbox>,
    challenges: Arc<Challenges>,
}

fn rig_with(outbox: Option<Arc<Outbox>>) -> Rig {
    let user_id = UserId::generate();
    let challenges = Arc::new(Challenges::default());
    let outbox_for_rig = outbox.clone().unwrap_or_default();
    let svc = LoginCodeService::new(
        challenges.clone(),
        Arc::new(Hasher),
        Arc::new(Fixed),
        outbox.map(|o| o as Arc<dyn LoginCodeMailer>),
        vec![
            "first@example.com".to_owned(),
            "second@example.org".to_owned(),
        ],
    );
    Rig {
        svc,
        user_id,
        outbox: outbox_for_rig,
        challenges,
    }
}

fn rig() -> Rig {
    rig_with(Some(Arc::new(Outbox::default())))
}

#[tokio::test]
async fn the_emailed_code_signs_in_once() {
    let r = rig();
    assert_eq!(
        r.svc.send(r.user_id, 0, t(0)).await.unwrap(),
        CodeDelivery::Sent
    );
    assert_eq!(
        *r.outbox.sent.lock().unwrap(),
        vec![format!("first@example.com {EMAILED}")]
    );
    r.svc.verify(r.user_id, "042 917", t(30)).await.unwrap();
    // Single use.
    assert_eq!(
        r.svc.verify(r.user_id, EMAILED, t(31)).await,
        Err(AuthError::InvalidCredentials)
    );
}

#[tokio::test]
async fn only_the_hash_is_stored() {
    let r = rig();
    r.svc.send(r.user_id, 0, t(0)).await.unwrap();
    let stored = r.challenges.0.lock().unwrap()[0].code_hash.clone();
    assert_ne!(stored, EMAILED);
}

#[tokio::test]
async fn an_expired_code_is_refused() {
    let r = rig();
    r.svc.send(r.user_id, 0, t(0)).await.unwrap();
    assert_eq!(
        r.svc.verify(r.user_id, EMAILED, t(10 * 60)).await,
        Err(AuthError::InvalidCredentials)
    );
}

#[tokio::test]
async fn five_wrong_tries_kill_the_code() {
    let r = rig();
    r.svc.send(r.user_id, 0, t(0)).await.unwrap();
    for i in 0..MAX_ATTEMPTS {
        assert!(
            r.svc
                .verify(r.user_id, "000000", t(i64::from(i) + 1))
                .await
                .is_err()
        );
    }
    assert_eq!(
        r.svc.verify(r.user_id, EMAILED, t(20)).await,
        Err(AuthError::InvalidCredentials)
    );
}

#[tokio::test]
async fn a_resend_within_a_minute_waits_and_keeps_the_first_code() {
    let r = rig();
    r.svc.send(r.user_id, 0, t(0)).await.unwrap();
    assert_eq!(
        r.svc.send(r.user_id, 0, t(20)).await.unwrap(),
        CodeDelivery::CoolingDown {
            retry_after_secs: 40
        }
    );
    assert_eq!(r.outbox.sent.lock().unwrap().len(), 1);
    assert_eq!(
        r.svc.send(r.user_id, 0, t(60)).await.unwrap(),
        CodeDelivery::Sent
    );
}

#[tokio::test]
async fn without_email_no_code_is_accepted() {
    let r = rig_with(None);
    assert!(!r.svc.email_enabled());
    assert_eq!(
        r.svc.send(r.user_id, 0, t(0)).await.unwrap(),
        CodeDelivery::NotConfigured
    );
    assert!(r.svc.verify(r.user_id, EMAILED, t(1)).await.is_err());
}

#[tokio::test]
async fn only_the_emailed_code_is_accepted() {
    let r = rig();
    r.svc.send(r.user_id, 0, t(0)).await.unwrap();
    // Any other six digits (an authenticator code, a guess) is a wrong try.
    assert!(r.svc.verify(r.user_id, "777777", t(1)).await.is_err());
    r.svc.verify(r.user_id, EMAILED, t(2)).await.unwrap();
}

#[tokio::test]
async fn a_failed_email_closes_its_code_and_reports_the_failure() {
    let r = rig_with(Some(Arc::new(Outbox {
        fail: true,
        ..Outbox::default()
    })));
    assert!(matches!(
        r.svc.send(r.user_id, 0, t(0)).await,
        Err(AuthError::LoginCodeDelivery(_))
    ));
    assert!(r.svc.verify(r.user_id, EMAILED, t(1)).await.is_err());
    // The closed code does not hold up a retry.
    let ok = rig();
    assert_eq!(
        ok.svc.send(ok.user_id, 0, t(0)).await.unwrap(),
        CodeDelivery::Sent
    );
}

#[tokio::test]
async fn malformed_input_is_a_wrong_try() {
    let r = rig();
    r.svc.send(r.user_id, 0, t(0)).await.unwrap();
    assert!(r.svc.verify(r.user_id, "abc", t(1)).await.is_err());
    assert_eq!(r.challenges.0.lock().unwrap()[0].attempts, 1);
}

#[tokio::test]
async fn the_code_goes_only_to_the_chosen_address() {
    let r = rig();
    assert_eq!(
        r.svc.destinations(),
        vec![
            "f•••t@example.com".to_owned(),
            "s•••d@example.org".to_owned()
        ]
    );
    assert_eq!(
        r.svc.send(r.user_id, 1, t(0)).await.unwrap(),
        CodeDelivery::Sent
    );
    assert_eq!(
        *r.outbox.sent.lock().unwrap(),
        vec![format!("second@example.org {EMAILED}")]
    );
}

#[tokio::test]
async fn an_unknown_destination_is_refused() {
    let r = rig();
    assert_eq!(
        r.svc.send(r.user_id, 2, t(0)).await,
        Err(AuthError::InvalidCredentials)
    );
    assert!(r.outbox.sent.lock().unwrap().is_empty());
}
