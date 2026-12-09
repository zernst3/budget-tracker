//! The second sign-in step: emailed codes, with the authenticator code as a
//! fallback (`budget_domain::login_code`, `BUDGET-AUTH-GATE-1`).
//!
//! The caller (the sign-in server functions) runs this only after the first
//! step (passkey or password) has identified the user. [`LoginCodeService::send`]
//! issues and emails a code; [`LoginCodeService::verify`] accepts either that
//! code or a current authenticator (TOTP) code. A wrong answer counts against
//! the open code and closes it at the limit.

use std::sync::Arc;

use chrono::{DateTime, Utc};

use budget_domain::auth::{AuthError, PasswordHasher, TotpService};
use budget_domain::ids::UserId;
use budget_domain::login_code::{
    CODE_TTL_MINUTES, LoginChallenge, LoginChallengeRepository, LoginCodeGenerator,
    LoginCodeMailer, normalize_code,
};
use budget_domain::repositories::UserRepository;

/// What happened when a code was requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeDelivery {
    /// A new code was emailed.
    Sent,
    /// A code was emailed less than a minute ago; the earlier one still works.
    CoolingDown {
        /// Seconds until another code may be sent.
        retry_after_secs: i64,
    },
    /// Emailed codes are not configured here; use the authenticator code.
    NotConfigured,
}

/// Issues and checks sign-in codes (`SERVICE-DI-1`: collaborators injected).
#[derive(Clone)]
pub struct LoginCodeService {
    users: Arc<dyn UserRepository>,
    challenges: Arc<dyn LoginChallengeRepository>,
    hasher: Arc<dyn PasswordHasher>,
    totp: Arc<dyn TotpService>,
    generator: Arc<dyn LoginCodeGenerator>,
    mailer: Option<Arc<dyn LoginCodeMailer>>,
}

impl LoginCodeService {
    /// Wire the service. `mailer` is `None` where email is not configured;
    /// sign-in then takes the authenticator code only.
    #[must_use]
    pub fn new(
        users: Arc<dyn UserRepository>,
        challenges: Arc<dyn LoginChallengeRepository>,
        hasher: Arc<dyn PasswordHasher>,
        totp: Arc<dyn TotpService>,
        generator: Arc<dyn LoginCodeGenerator>,
        mailer: Option<Arc<dyn LoginCodeMailer>>,
    ) -> Self {
        Self {
            users,
            challenges,
            hasher,
            totp,
            generator,
            mailer,
        }
    }

    /// Whether emailed codes are configured.
    #[must_use]
    pub fn email_enabled(&self) -> bool {
        self.mailer.is_some()
    }

    /// Email a fresh code to the account's mailbox, unless one went out within
    /// the cooldown.
    ///
    /// The challenge is saved before the email is sent, so a code that arrives
    /// always verifies. If sending fails the saved challenge is closed, and the
    /// error is returned so the caller can offer the authenticator code.
    ///
    /// # Errors
    /// - [`AuthError::LoginCodeDelivery`] when the email could not be sent.
    /// - [`AuthError::PasswordHashing`] on a hashing fault.
    /// - [`AuthError::Repository`] on a persistence failure.
    pub async fn send(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<CodeDelivery, AuthError> {
        let Some(mailer) = &self.mailer else {
            return Ok(CodeDelivery::NotConfigured);
        };
        if let Some(latest) = self.challenges.latest_for_user(user_id).await?
            && latest.is_open(now)
            && let Some(retry_after_secs) = latest.cooldown_remaining_secs(now)
        {
            return Ok(CodeDelivery::CoolingDown { retry_after_secs });
        }

        let code = self.generator.generate();
        let mut challenge = LoginChallenge::issue(user_id, self.hasher.hash(&code)?, now);
        self.challenges.save(&challenge).await?;

        if let Err(err) = mailer.send_login_code(&code, CODE_TTL_MINUTES).await {
            challenge.consume(now);
            self.challenges.save(&challenge).await?;
            return Err(err);
        }
        Ok(CodeDelivery::Sent)
    }

    /// Accept the second step: the newest open emailed code, or a current
    /// authenticator code. Either one closes the open emailed code.
    ///
    /// A wrong answer counts against the open emailed code (closing it at the
    /// limit) and returns the opaque [`AuthError::InvalidCredentials`]; the
    /// answer never says which check failed.
    ///
    /// # Errors
    /// - [`AuthError::InvalidCredentials`] for a wrong, expired or used code.
    /// - [`AuthError::PasswordHashing`] / [`AuthError::Totp`] on an engine fault.
    /// - [`AuthError::Repository`] on a persistence failure.
    pub async fn verify(
        &self,
        user_id: UserId,
        input: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AuthError> {
        let mut open = self
            .challenges
            .latest_for_user(user_id)
            .await?
            .filter(|c| c.is_open(now));

        let accepted = match normalize_code(input) {
            None => false,
            Some(code) => {
                self.matches_emailed(open.as_ref(), &code)?
                    || self.matches_totp(user_id, &code).await?
            }
        };

        if let Some(challenge) = open.as_mut() {
            if accepted {
                challenge.consume(now);
            } else {
                challenge.record_wrong_attempt(now);
            }
            self.challenges.save(challenge).await?;
        }
        if accepted {
            Ok(())
        } else {
            Err(AuthError::InvalidCredentials)
        }
    }

    fn matches_emailed(
        &self,
        open: Option<&LoginChallenge>,
        code: &str,
    ) -> Result<bool, AuthError> {
        match open {
            Some(challenge) => self.hasher.verify(code, &challenge.code_hash),
            None => Ok(false),
        }
    }

    async fn matches_totp(&self, user_id: UserId, code: &str) -> Result<bool, AuthError> {
        let Some(user) = self.users.find_by_id(user_id).await? else {
            return Ok(false);
        };
        match user.totp_secret.as_deref() {
            Some(secret) => self.totp.verify(secret, code),
            None => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests;
