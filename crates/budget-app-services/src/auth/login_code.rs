//! The second sign-in step: emailed codes (`budget_domain::login_code`,
//! `BUDGET-AUTH-GATE-1`).
//!
//! The caller (the sign-in server functions) runs this only after the first
//! step (passkey or password) has identified the user. The owner picks one of
//! the configured addresses ([`LoginCodeService::destinations`], masked);
//! [`LoginCodeService::send`] issues a code and emails it there only;
//! [`LoginCodeService::verify`] accepts only that code. A wrong answer counts against the open code and closes it at the
//! limit. There is no authenticator-app fallback.

use std::sync::Arc;

use chrono::{DateTime, Utc};

use budget_domain::auth::{AuthError, PasswordHasher};
use budget_domain::ids::UserId;
use budget_domain::login_code::{
    CODE_TTL_MINUTES, LoginChallenge, LoginChallengeRepository, LoginCodeGenerator,
    LoginCodeMailer, mask_email, normalize_code,
};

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
    /// Emailed codes are not configured here, so step two cannot be passed
    /// (local runs use `LOCAL_LOGIN` or `LOGIN_CODE_DEV_FILE`).
    NotConfigured,
}

/// Issues and checks sign-in codes (`SERVICE-DI-1`: collaborators injected).
#[derive(Clone)]
pub struct LoginCodeService {
    challenges: Arc<dyn LoginChallengeRepository>,
    hasher: Arc<dyn PasswordHasher>,
    generator: Arc<dyn LoginCodeGenerator>,
    mailer: Option<Arc<dyn LoginCodeMailer>>,
    recipients: Vec<String>,
}

impl LoginCodeService {
    /// Wire the service. `recipients` are the owner's addresses, in the order
    /// offered. `mailer` is `None` (or `recipients` empty) where email is not
    /// configured; no code can then be sent or accepted.
    #[must_use]
    pub fn new(
        challenges: Arc<dyn LoginChallengeRepository>,
        hasher: Arc<dyn PasswordHasher>,
        generator: Arc<dyn LoginCodeGenerator>,
        mailer: Option<Arc<dyn LoginCodeMailer>>,
        recipients: Vec<String>,
    ) -> Self {
        Self {
            challenges,
            hasher,
            generator,
            mailer,
            recipients,
        }
    }

    /// The addresses a code can go to, masked, in configured order. Shown only
    /// after step one.
    #[must_use]
    pub fn destinations(&self) -> Vec<String> {
        self.recipients.iter().map(|a| mask_email(a)).collect()
    }

    /// Whether emailed codes are configured.
    #[must_use]
    pub fn email_enabled(&self) -> bool {
        self.mailer.is_some() && !self.recipients.is_empty()
    }

    /// Email a fresh code to the configured address at position `destination`,
    /// unless a code went out within the cooldown.
    ///
    /// The challenge is saved before the email is sent, so a code that arrives
    /// always verifies. If sending fails the saved challenge is closed, and the
    /// error is returned so the caller can suggest trying again.
    ///
    /// # Errors
    /// - [`AuthError::InvalidCredentials`] when `destination` names no
    ///   configured address.
    /// - [`AuthError::LoginCodeDelivery`] when the email could not be sent.
    /// - [`AuthError::PasswordHashing`] on a hashing fault.
    /// - [`AuthError::Repository`] on a persistence failure.
    pub async fn send(
        &self,
        user_id: UserId,
        destination: usize,
        now: DateTime<Utc>,
    ) -> Result<CodeDelivery, AuthError> {
        let Some(mailer) = self.mailer.as_ref().filter(|_| !self.recipients.is_empty()) else {
            return Ok(CodeDelivery::NotConfigured);
        };
        let Some(to) = self.recipients.get(destination) else {
            return Err(AuthError::InvalidCredentials);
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

        if let Err(err) = mailer.send_login_code(to, &code, CODE_TTL_MINUTES).await {
            challenge.consume(now);
            self.challenges.save(&challenge).await?;
            return Err(err);
        }
        Ok(CodeDelivery::Sent)
    }

    /// Accept the second step: the newest open emailed code, which it closes.
    ///
    /// A wrong answer counts against the open code (closing it at the limit)
    /// and returns the opaque [`AuthError::InvalidCredentials`].
    ///
    /// # Errors
    /// - [`AuthError::InvalidCredentials`] for a wrong, expired or used code.
    /// - [`AuthError::PasswordHashing`] on a hashing fault.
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
            Some(code) => self.matches_emailed(open.as_ref(), &code)?,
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
}

#[cfg(test)]
mod tests;
