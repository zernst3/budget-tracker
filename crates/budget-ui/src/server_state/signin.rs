//! Server state and session bookkeeping for the two-step sign-in
//! (`budget_domain::login_code`, `BUDGET-AUTH-GATE-1`).
//!
//! Step one (passkey or password) leaves a *pending* sign-in in the session:
//! who passed it and when. It is NOT a signed-in session; the gate reads a
//! different key. Step two (the emailed code) turns it into a signed-in
//! session that lasts 24 hours. A pending sign-in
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
use budget_infrastructure::PostgresLoginChallengeRepository;
use budget_infrastructure::auth::{
    Argon2idHasher, AzureKeyVault, EnvSecretVault, FileLoginCodeMailer, MAILGUN_DEFAULT_BASE_URL,
    MailgunLoginCodeMailer, OsRngLoginCodeGenerator,
};

use super::DEPLOYED_CONTAINER_ENV;
use crate::services::signin::{CodeEmail, SecondStep};

/// Session key holding the [`PendingSignin`].
pub const SESSION_PENDING_SIGNIN_KEY: &str = "auth.pending_signin";

/// Where emailed codes go: one or more of the owner's mailboxes,
/// comma-separated. Every address gets each code.
pub const LOGIN_CODE_EMAILS_ENV: &str = "LOGIN_CODE_EMAILS";
/// Mailgun sending domain, e.g. `mg.zachary-ernst.dev`.
pub const MAILGUN_DOMAIN_ENV: &str = "MAILGUN_DOMAIN";
/// Optional Mailgun API base (the EU region differs).
pub const MAILGUN_BASE_URL_ENV: &str = "MAILGUN_BASE_URL";
/// The address offered in dev-file mode when `LOGIN_CODE_EMAILS` is unset.
pub const DEV_FILE_PLACEHOLDER_ADDRESS: &str = "code-file@localhost.test";

/// Optional: the Key Vault holding `mailgun-api-key`, when it is not the
/// app's own vault (`KEY_VAULT_URL`).
pub const MAILGUN_KEY_VAULT_URL_ENV: &str = "MAILGUN_KEY_VAULT_URL";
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
    /// LOCAL ONLY: write each code to this file. `to` lists the addresses to
    /// offer (from `LOGIN_CODE_EMAILS`, or one placeholder).
    DevFile {
        /// The code file.
        path: PathBuf,
        /// Addresses offered at sign-in.
        to: Vec<String>,
    },
    /// Email through Mailgun.
    Mailgun {
        /// Sending domain.
        domain: String,
        /// The owner's mailboxes.
        to: Vec<String>,
    },
    /// No email, so step two cannot be passed (local runs only; use
    /// `LOCAL_LOGIN` or `LOGIN_CODE_DEV_FILE`).
    Off,
}

fn non_empty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|v| !v.is_empty())
}

/// Decide delivery from the raw env values (pure, unit-tested).
///
/// # Errors
/// When the dev file is requested in a deployed container; when only one of
/// `LOGIN_CODE_EMAILS` / `MAILGUN_DOMAIN` is set; when an address is not a
/// valid email; or when a deployed container has no email at all (nobody
/// could sign in).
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
        let to = match non_empty(to) {
            Some(raw) => parse_addresses(raw)?,
            None => vec![DEV_FILE_PLACEHOLDER_ADDRESS.to_owned()],
        };
        return Ok(MailerChoice::DevFile {
            path: PathBuf::from(path),
            to,
        });
    }
    match (non_empty(to), non_empty(domain)) {
        (Some(to), Some(domain)) => Ok(MailerChoice::Mailgun {
            domain: domain.to_owned(),
            to: parse_addresses(to)?,
        }),
        (None, None) if non_empty(deployed).is_some() => Err(format!(
            "{LOGIN_CODE_EMAILS_ENV} and {MAILGUN_DOMAIN_ENV} must be set in a deployed \
             container: the emailed code is the only second sign-in step"
        )),
        (None, None) => Ok(MailerChoice::Off),
        _ => Err(format!(
            "set both {LOGIN_CODE_EMAILS_ENV} and {MAILGUN_DOMAIN_ENV}, or neither"
        )),
    }
}

/// Split and validate a comma-separated address list.
fn parse_addresses(raw: &str) -> Result<Vec<String>, String> {
    let addresses: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(|a| {
            budget_domain::validated::Email::try_new(a)
                .map(|e| e.as_str().to_owned())
                .map_err(|_| format!("{LOGIN_CODE_EMAILS_ENV} holds an invalid address"))
        })
        .collect::<Result<_, _>>()?;
    if addresses.is_empty() {
        return Err(format!("{LOGIN_CODE_EMAILS_ENV} holds no address"));
    }
    Ok(addresses)
}

impl SigninState {
    /// Wire the service from the environment.
    ///
    /// # Errors
    /// A message when the mail settings are inconsistent or the vault client
    /// cannot be built.
    pub fn from_env(challenges_db: DatabaseConnection) -> Result<Self, String> {
        let env = |k: &str| std::env::var(k).ok();
        let choice = resolve_mailer_choice(
            env(LOGIN_CODE_DEV_FILE_ENV).as_deref(),
            env(LOGIN_CODE_EMAILS_ENV).as_deref(),
            env(MAILGUN_DOMAIN_ENV).as_deref(),
            env(DEPLOYED_CONTAINER_ENV).as_deref(),
        )?;
        let (mailer, recipients): (Option<Arc<dyn LoginCodeMailer>>, Vec<String>) = match choice {
            MailerChoice::DevFile { path, to } => {
                tracing::warn!(
                    "{LOGIN_CODE_DEV_FILE_ENV} is set: sign-in codes are written to a local \
                     file instead of emailed. Local use only."
                );
                (Some(Arc::new(FileLoginCodeMailer::new(path))), to)
            }
            MailerChoice::Mailgun { domain, to } => {
                // The mail key may live in a different vault from the app's own
                // secrets (MAILGUN_KEY_VAULT_URL); by default it is KEY_VAULT_URL.
                let vault_url = env(MAILGUN_KEY_VAULT_URL_ENV)
                    .filter(|v| !v.trim().is_empty())
                    .or_else(|| env("KEY_VAULT_URL"));
                let vault: Arc<dyn SecretVault> = match non_empty(vault_url.as_deref()) {
                    Some(url) => Arc::new(AzureKeyVault::new(url).map_err(|e| e.to_string())?),
                    None => Arc::new(EnvSecretVault::from_env()),
                };
                let base = env(MAILGUN_BASE_URL_ENV)
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| MAILGUN_DEFAULT_BASE_URL.to_owned());
                (
                    Some(Arc::new(
                        MailgunLoginCodeMailer::new(&base, &domain, vault)
                            .map_err(|e| e.to_string())?,
                    )),
                    to,
                )
            }
            MailerChoice::Off => {
                tracing::warn!(
                    "Emailed sign-in codes are off ({LOGIN_CODE_EMAILS_ENV} / {MAILGUN_DOMAIN_ENV} \
                     unset): password and passkey sign-in cannot finish. Use LOCAL_LOGIN=1 or \
                     {LOGIN_CODE_DEV_FILE_ENV} locally."
                );
                (None, Vec::new())
            }
        };
        let codes = LoginCodeService::new(
            Arc::new(PostgresLoginChallengeRepository::new(challenges_db)),
            Arc::new(Argon2idHasher::new()),
            Arc::new(OsRngLoginCodeGenerator),
            mailer,
            recipients,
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

/// Step one passed for `user_id`: record the pending sign-in and offer the
/// addresses a code can go to. With exactly one address the code is sent at
/// once; otherwise the owner picks ([`send_code`]).
///
/// # Errors
/// A 500 on a session or persistence fault. A failed email is not an error:
/// it is reported as [`CodeEmail::Failed`] so the user can send another.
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
    let destinations = state.codes.destinations();
    if !state.codes.email_enabled() {
        return Ok(SecondStep {
            destinations,
            email: Some(CodeEmail::Off),
            sent_to: None,
        });
    }
    if destinations.len() == 1 {
        return send_code(state, user_id, 0, now).await;
    }
    Ok(SecondStep {
        destinations,
        email: None,
        sent_to: None,
    })
}

/// Email a code for an open pending sign-in to the configured address at
/// position `destination` (or report the cooldown).
///
/// # Errors
/// A 400 for a position that names no address; a 500 on a persistence or
/// hashing fault.
pub async fn send_code(
    state: &SigninState,
    user_id: UserId,
    destination: usize,
    now: DateTime<Utc>,
) -> Result<SecondStep, ServerFnError> {
    let email = match state.codes.send(user_id, destination, now).await {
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
        Err(AuthError::InvalidCredentials) => {
            return Err(ServerFnError::ServerError {
                message: "unknown destination".to_owned(),
                code: 400,
                details: None,
            });
        }
        Err(_) => return Err(ServerFnError::new("could not issue a sign-in code")),
    };
    Ok(SecondStep {
        destinations: state.codes.destinations(),
        email: Some(email),
        sent_to: Some(destination),
    })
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
            resolve_mailer_choice(
                None,
                Some(" me@x.com, other@y.org ,"),
                Some("mg.x.dev"),
                Some("app")
            ),
            Ok(MailerChoice::Mailgun {
                domain: "mg.x.dev".into(),
                to: vec!["me@x.com".into(), "other@y.org".into()]
            })
        );
        assert!(
            resolve_mailer_choice(
                None,
                Some("me@x.com, not-an-address"),
                Some("mg.x.dev"),
                None
            )
            .is_err()
        );
        assert!(
            resolve_mailer_choice(None, None, None, Some("budget-app")).is_err(),
            "a deployment without email could not be signed into"
        );
        assert!(resolve_mailer_choice(None, Some("me@x.com"), None, None).is_err());
        assert_eq!(
            resolve_mailer_choice(Some("/tmp/c"), None, None, None),
            Ok(MailerChoice::DevFile {
                path: "/tmp/c".into(),
                to: vec![DEV_FILE_PLACEHOLDER_ADDRESS.to_owned()]
            })
        );
        assert_eq!(
            resolve_mailer_choice(Some("/tmp/c"), Some("a@x.com,b@y.org"), None, None),
            Ok(MailerChoice::DevFile {
                path: "/tmp/c".into(),
                to: vec!["a@x.com".to_owned(), "b@y.org".to_owned()]
            })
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
