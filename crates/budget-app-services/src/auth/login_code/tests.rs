//! `LoginCodeService`: the emailed second sign-in step and its limits.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};

use budget_domain::RepositoryError;
use budget_domain::auth::{AuthError, PasswordHasher, TotpEnrollment, TotpService};
use budget_domain::ids::UserId;
use budget_domain::login_code::{
    LoginChallenge, LoginChallengeRepository, LoginCodeGenerator, LoginCodeMailer, MAX_ATTEMPTS,
};
use budget_domain::repositories::UserRepository;
use budget_domain::uow::UnitOfWork;
use budget_domain::user::User;
use budget_domain::validated::Email;

use super::{CodeDelivery, LoginCodeService};

const TOTP_SECRET: &str = "SECRET";
const TOTP_CODE: &str = "777777";
const EMAILED: &str = "042917";

struct Users(User);

#[async_trait]
impl UserRepository for Users {
    async fn find_by_id(&self, id: UserId) -> Result<Option<User>, RepositoryError> {
        Ok((self.0.id == id).then(|| self.0.clone()))
    }
    async fn find_by_email(&self, email: &str) -> Result<Option<User>, RepositoryError> {
        Ok((self.0.email.as_str() == email).then(|| self.0.clone()))
    }
    async fn save(&self, _: &User, _: Option<&dyn UnitOfWork>) -> Result<(), RepositoryError> {
        Ok(())
    }
}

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

struct Totp;

impl TotpService for Totp {
    fn enroll(&self, _: &str) -> Result<TotpEnrollment, AuthError> {
        unreachable!()
    }
    fn verify(&self, secret: &str, code: &str) -> Result<bool, AuthError> {
        Ok(secret == TOTP_SECRET && code == TOTP_CODE)
    }
    fn provisioning_uri(&self, _: &str, _: &str) -> Result<String, AuthError> {
        unreachable!()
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
    async fn send_login_code(&self, code: &str, _: i64) -> Result<(), AuthError> {
        if self.fail {
            return Err(AuthError::LoginCodeDelivery("down".to_owned()));
        }
        self.sent.lock().unwrap().push(code.to_owned());
        Ok(())
    }
}

fn user() -> User {
    User {
        id: UserId::generate(),
        email: Email::try_new("me@example.com").unwrap(),
        password_hash: "hash:pw".to_owned(),
        totp_secret: Some(TOTP_SECRET.to_owned()),
        tracking_start_date: chrono::NaiveDate::from_ymd_opt(2026, 7, 1).unwrap(),
        created_at: Utc::now(),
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
    let u = user();
    let user_id = u.id;
    let challenges = Arc::new(Challenges::default());
    let outbox_for_rig = outbox.clone().unwrap_or_default();
    let svc = LoginCodeService::new(
        Arc::new(Users(u)),
        challenges.clone(),
        Arc::new(Hasher),
        Arc::new(Totp),
        Arc::new(Fixed),
        outbox.map(|o| o as Arc<dyn LoginCodeMailer>),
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
        r.svc.send(r.user_id, t(0)).await.unwrap(),
        CodeDelivery::Sent
    );
    assert_eq!(*r.outbox.sent.lock().unwrap(), vec![EMAILED.to_owned()]);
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
    r.svc.send(r.user_id, t(0)).await.unwrap();
    let stored = r.challenges.0.lock().unwrap()[0].code_hash.clone();
    assert_ne!(stored, EMAILED);
}

#[tokio::test]
async fn an_expired_code_is_refused() {
    let r = rig();
    r.svc.send(r.user_id, t(0)).await.unwrap();
    assert_eq!(
        r.svc.verify(r.user_id, EMAILED, t(10 * 60)).await,
        Err(AuthError::InvalidCredentials)
    );
}

#[tokio::test]
async fn five_wrong_tries_kill_the_code() {
    let r = rig();
    r.svc.send(r.user_id, t(0)).await.unwrap();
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
    r.svc.send(r.user_id, t(0)).await.unwrap();
    assert_eq!(
        r.svc.send(r.user_id, t(20)).await.unwrap(),
        CodeDelivery::CoolingDown {
            retry_after_secs: 40
        }
    );
    assert_eq!(r.outbox.sent.lock().unwrap().len(), 1);
    assert_eq!(
        r.svc.send(r.user_id, t(60)).await.unwrap(),
        CodeDelivery::Sent
    );
}

#[tokio::test]
async fn the_authenticator_code_works_instead_and_closes_the_emailed_one() {
    let r = rig();
    r.svc.send(r.user_id, t(0)).await.unwrap();
    r.svc.verify(r.user_id, TOTP_CODE, t(5)).await.unwrap();
    assert_eq!(
        r.svc.verify(r.user_id, EMAILED, t(6)).await,
        Err(AuthError::InvalidCredentials)
    );
}

#[tokio::test]
async fn without_email_only_the_authenticator_code_works() {
    let r = rig_with(None);
    assert!(!r.svc.email_enabled());
    assert_eq!(
        r.svc.send(r.user_id, t(0)).await.unwrap(),
        CodeDelivery::NotConfigured
    );
    assert!(r.svc.verify(r.user_id, EMAILED, t(1)).await.is_err());
    r.svc.verify(r.user_id, TOTP_CODE, t(2)).await.unwrap();
}

#[tokio::test]
async fn a_failed_email_closes_its_code_and_reports_the_failure() {
    let r = rig_with(Some(Arc::new(Outbox {
        fail: true,
        ..Outbox::default()
    })));
    assert!(matches!(
        r.svc.send(r.user_id, t(0)).await,
        Err(AuthError::LoginCodeDelivery(_))
    ));
    assert!(r.svc.verify(r.user_id, EMAILED, t(1)).await.is_err());
    // The closed code does not hold up a retry.
    let ok = rig();
    assert_eq!(
        ok.svc.send(ok.user_id, t(0)).await.unwrap(),
        CodeDelivery::Sent
    );
}

#[tokio::test]
async fn malformed_input_is_a_wrong_try() {
    let r = rig();
    r.svc.send(r.user_id, t(0)).await.unwrap();
    assert!(r.svc.verify(r.user_id, "abc", t(1)).await.is_err());
    assert_eq!(r.challenges.0.lock().unwrap()[0].attempts, 1);
}
