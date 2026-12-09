//! Server state and session bookkeeping for the two-step sign-in
//! (`budget_domain::login_code`, `BUDGET-AUTH-GATE-1`).
//!
//! Step one (passkey or password) leaves a *pending* sign-in in the session:
//! who passed it and when. It is NOT a signed-in session; the gate reads a
//! different key. Step two (the emailed code, or the authenticator code)
//! turns it into a signed-in session that lasts 24 hours. A pending sign-in
//! lasts [`CODE_TTL_MINUTES`] and allows [`MAX_ATTEMPTS`] wrong codes, after
//! which step one must be repeated.

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use dioxus::prelude::ServerFnError;
use sea_orm::DatabaseConnection;
use tower_sessions::Session;

use budget_app_services::{CodeDelivery, LoginCodeService};
use budget_domain::auth::{AuthError, SecretVault};
use budget_domain::ids::UserId;
use budget_domain::login_code::{CODE_TTL_MINUTES, LoginCodeMailer, MAX_ATTEMPTS};
use budget_domain::repositories::UserRepository;
use budget_infrastructure::PostgresLoginChallengeRepository;
use budget_infrastructure::auth::{
    Argon2idHasher, AzureKeyVault, EnvSecretVault, FileLoginCodeMailer, MAILGUN_DEFAULT_BASE_URL,
    MailgunLoginCodeMailer, OsRngLoginCodeGenerator,
};

use super::DEPLOYED_CONTAINER_ENV;
use crate::services::signin::{CodeEmail, SecondStep};

/// Session key holding the [`PendingSignin`].
pub const SESSION_PENDING_SIGNIN_KEY: &str = "auth.pending_signin";

/// Where emailed codes go: the account's mailbox (`LOGIN_CODE_EMAIL`).
pub const LOGIN_CODE_EMAIL_ENV: &str = "LOGIN_CODE_EMAIL";
/// Mailgun sending domain, e.g. `mg.zachary-ernst.dev`.
pub const MAILGUN_DOMAIN_ENV: &str = "MAILGUN_DOMAIN";
/// Optional Mailgun API base (the EU region differs).
pub const MAILGUN_BASE_URL_ENV: &str = "MAILGUN_BASE_URL";
/// LOCAL ONLY: write codes to this file instead of emailing them.
pub const LOGIN_CODE_DEV_FILE_ENV: &str = "LOGIN_CODE_DEV_FILE";

/// Step one passed; step two not yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PendingSignin {
    /// Who passed step one.
    pub user_id: UserId,
    /// When step one passed (unix seconds).
    pub started_at: i64,
    /// Wrong second-step answers so far.
    pub wrong_tries: i32,
}

impl PendingSignin {
    /// Whether step two may still be attempted at `now`.
    #[must_use]
    pub fn is_open(&self, now: DateTime<Utc>) -> bool {
        let age = now.timestamp() - self.started_at;
        (0..CODE_TTL_MINUTES * 60).contains(&age) && self.wrong_tries < MAX_ATTEMPTS
    }
}

/// The emailed-code service, mounted as an Axum `Extension`.
#[derive(Clone)]
pub struct SigninState {
    /// Issues and checks the second-step codes.
    pub codes: Arc<LoginCodeService>,
}

/// How codes are delivered, decided from the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailerChoice {
    /// LOCAL ONLY: write each code to this file.
    DevFile(PathBuf),
    /// Email through Mailgun.
    Mailgun {
        /// Sending domain.
        domain: String,
        /// The account's mailbox.
        to: String,
    },
    /// No email: the authenticator code is the only second step.
    Off,
}

fn non_empty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|v| !v.is_empty())
}

/// Decide delivery from the raw env values (pure, unit-tested).
///
/// # Errors
/// When the dev file is requested in a deployed container, or only one of
/// `LOGIN_CODE_EMAIL` / `MAILGUN_DOMAIN` is set.
pub fn resolve_mailer_choice(
    dev_file: Option<&str>,
    to: Option<&str>,
    domain: Option<&str>,
    deployed: Option<&str>,
) -> Result<MailerChoice, String> {
    if let Some(path) = non_empty(dev_file) {
        if non_empty(deployed).is_some() {
            return Err(format!(
                "{LOGIN_CODE_DEV_FILE_ENV} is set inside a deployed container \
                 ({DEPLOYED_CONTAINER_ENV}); it is local-only. Remove it from the deployment."
            ));
        }
        return Ok(MailerChoice::DevFile(PathBuf::from(path)));
    }
    match (non_empty(to), non_empty(domain)) {
        (Some(to), Some(domain)) => Ok(MailerChoice::Mailgun {
            domain: domain.to_owned(),
            to: to.to_owned(),
        }),
        (None, None) => Ok(MailerChoice::Off),
        _ => Err(format!(
            "set both {LOGIN_CODE_EMAIL_ENV} and {MAILGUN_DOMAIN_ENV}, or neither"
        )),
    }
}

impl SigninState {
    /// Wire the service from the environment.
    ///
    /// # Errors
    /// A message when the mail settings are inconsistent or the vault client
    /// cannot be built.
    pub fn from_env(
        users: Arc<dyn UserRepository>,
        challenges_db: DatabaseConnection,
    ) -> Result<Self, String> {
        let env = |k: &str| std::env::var(k).ok();
        let choice = resolve_mailer_choice(
            env(LOGIN_CODE_DEV_FILE_ENV).as_deref(),
            env(LOGIN_CODE_EMAIL_ENV).as_deref(),
            env(MAILGUN_DOMAIN_ENV).as_deref(),
            env(DEPLOYED_CONTAINER_ENV).as_deref(),
        )?;
        let mailer: Option<Arc<dyn LoginCodeMailer>> = match choice {
            MailerChoice::DevFile(path) => {
                tracing::warn!(
                    "{LOGIN_CODE_DEV_FILE_ENV} is set: sign-in codes are written to a local \
                     file instead of emailed. Local use only."
                );
                Some(Arc::new(FileLoginCodeMailer::new(path)))
            }
            MailerChoice::Mailgun { domain, to } => {
                let vault: Arc<dyn SecretVault> = match non_empty(env("KEY_VAULT_URL").as_deref()) {
                    Some(url) => Arc::new(AzureKeyVault::new(url).map_err(|e| e.to_string())?),
                    None => Arc::new(EnvSecretVault::from_env()),
                };
                let base = env(MAILGUN_BASE_URL_ENV)
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| MAILGUN_DEFAULT_BASE_URL.to_owned());
                Some(Arc::new(
                    MailgunLoginCodeMailer::new(&base, &domain, &to, vault)
                        .map_err(|e| e.to_string())?,
                ))
            }
            MailerChoice::Off => {
                tracing::warn!(
                    "Emailed sign-in codes are off ({LOGIN_CODE_EMAIL_ENV} / {MAILGUN_DOMAIN_ENV} \
                     unset): the authenticator code is the only second sign-in step."
                );
                None
            }
        };
        let codes = LoginCodeService::new(
            users,
            Arc::new(PostgresLoginChallengeRepository::new(challenges_db)),
            Arc::new(Argon2idHasher::new()),
            super::totp_from_env(),
            Arc::new(OsRngLoginCodeGenerator),
            mailer,
        );
        Ok(Self {
            codes: Arc::new(codes),
        })
    }

    /// Pull the state out of the request.
    ///
    /// # Errors
    /// A 500 when the state is not mounted (a wiring fault).
    pub async fn extract() -> Result<Self, ServerFnError> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        FullstackContext::extract::<Extension<Self>, _>()
            .await
            .map(|Extension(state)| state)
            .map_err(|_| ServerFnError::new("sign-in unavailable"))
    }
}

fn session_fault() -> ServerFnError {
    ServerFnError::new("session unavailable")
}

/// Step one passed for `user_id`: record the pending sign-in and email a code.
///
/// # Errors
/// A 500 on a session or persistence fault. A failed email is not an error:
/// it is reported as [`CodeEmail::Failed`] so the authenticator code can be
/// used instead.
pub async fn begin_second_step(
    session: &Session,
    state: &SigninState,
    user_id: UserId,
) -> Result<SecondStep, ServerFnError> {
    let now = Utc::now();
    let pending = PendingSignin {
        user_id,
        started_at: now.timestamp(),
        wrong_tries: 0,
    };
    session
        .insert(SESSION_PENDING_SIGNIN_KEY, pending)
        .await
        .map_err(|_| session_fault())?;
    send_code(state, user_id, now).await
}

/// Email a code for an open pending sign-in (or report the cooldown).
///
/// # Errors
/// A 500 on a persistence or hashing fault.
pub async fn send_code(
    state: &SigninState,
    user_id: UserId,
    now: DateTime<Utc>,
) -> Result<SecondStep, ServerFnError> {
    let email = match state.codes.send(user_id, now).await {
        Ok(CodeDelivery::Sent) => CodeEmail::Sent,
        Ok(CodeDelivery::CoolingDown { retry_after_secs }) => {
            CodeEmail::CoolingDown { retry_after_secs }
        }
        Ok(CodeDelivery::NotConfigured) => CodeEmail::Off,
        Err(AuthError::LoginCodeDelivery(reason)) => {
            // The reason never contains the code or the key.
            tracing::error!(%reason, "emailing the sign-in code failed");
            CodeEmail::Failed
        }
        Err(_) => return Err(ServerFnError::new("could not issue a sign-in code")),
    };
    Ok(SecondStep { email })
}

/// The open pending sign-in, or `None` (absent, expired, or out of tries; a
/// closed one is removed).
///
/// # Errors
/// A 500 on a session fault.
pub async fn open_pending(
    session: &Session,
    now: DateTime<Utc>,
) -> Result<Option<PendingSignin>, ServerFnError> {
    let pending: Option<PendingSignin> = session
        .get(SESSION_PENDING_SIGNIN_KEY)
        .await
        .map_err(|_| session_fault())?;
    match pending {
        Some(p) if p.is_open(now) => Ok(Some(p)),
        Some(_) => {
            session
                .remove::<PendingSignin>(SESSION_PENDING_SIGNIN_KEY)
                .await
                .map_err(|_| session_fault())?;
            Ok(None)
        }
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn mail_settings_resolve() {
        assert_eq!(
            resolve_mailer_choice(None, None, None, None),
            Ok(MailerChoice::Off)
        );
        assert_eq!(
            resolve_mailer_choice(None, Some("me@x.com"), Some("mg.x.dev"), Some("app")),
            Ok(MailerChoice::Mailgun {
                domain: "mg.x.dev".into(),
                to: "me@x.com".into()
            })
        );
        assert!(resolve_mailer_choice(None, Some("me@x.com"), None, None).is_err());
        assert_eq!(
            resolve_mailer_choice(Some("/tmp/c"), None, None, None),
            Ok(MailerChoice::DevFile("/tmp/c".into()))
        );
        assert!(
            resolve_mailer_choice(Some("/tmp/c"), None, None, Some("budget-app")).is_err(),
            "the dev file is refused on a deployment"
        );
    }

    #[test]
    fn a_pending_sign_in_closes_after_ten_minutes_or_five_wrong_codes() {
        let now = DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap();
        let mut p = PendingSignin {
            user_id: UserId::generate(),
            started_at: now.timestamp(),
            wrong_tries: 0,
        };
        assert!(p.is_open(now + chrono::Duration::minutes(9)));
        assert!(!p.is_open(now + chrono::Duration::minutes(10)));
        p.wrong_tries = MAX_ATTEMPTS;
        assert!(!p.is_open(now));
    }
}
