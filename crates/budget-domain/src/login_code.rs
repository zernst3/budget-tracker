//! Emailed sign-in codes: the second sign-in step (`BUDGET-AUTH-GATE-1`).
//!
//! Signing in takes two steps. The first proves who you are with something
//! only you hold: a passkey (Face ID / Touch ID) or the password. The second
//! proves you can read the owner's mailbox: a 6-digit code emailed for this
//! sign-in (to every configured address). There is no authenticator-app
//! fallback. A completed sign-in lasts [`SIGNED_IN_HOURS`].
//!
//! Each code is a [`LoginChallenge`]: stored only as a hash, valid for
//! [`CODE_TTL_MINUTES`], usable once, and dead after [`MAX_ATTEMPTS`] wrong
//! tries. Only the user's newest challenge counts, and a new one cannot be
//! requested within [`RESEND_COOLDOWN_SECS`] of the last. The plaintext code
//! exists only between generation and the email; it is never stored, logged
//! or returned.
//!
//! This module holds the policy and the ports; the code generator, the mailer
//! and the repository live in `budget-infrastructure` (`DOMAIN-1`).

use chrono::{DateTime, Duration, Utc};

use crate::auth::AuthError;
use crate::error::RepositoryError;
use crate::ids::{LoginChallengeId, UserId};

/// How long an emailed code stays valid.
pub const CODE_TTL_MINUTES: i64 = 10;

/// Wrong tries allowed on one sign-in before it must start over from step one.
pub const MAX_ATTEMPTS: i32 = 5;

/// Minimum time between two emailed codes.
pub const RESEND_COOLDOWN_SECS: i64 = 60;

/// How long a completed sign-in lasts, from the moment it completes (hard
/// upper bound regardless of activity).
pub const SIGNED_IN_HOURS: i64 = 24;

/// How long an inactive session remains valid before automatic sign-out.
pub const SESSION_IDLE_MINUTES: i64 = 15;

/// The number of digits in an emailed code.
pub const CODE_DIGITS: usize = 6;

/// One emailed sign-in code (a row of `login_challenges`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginChallenge {
    /// Surrogate key (`DOMAIN-2`).
    pub id: LoginChallengeId,
    /// The user signing in.
    pub user_id: UserId,
    /// Argon2 hash of the code. The plaintext is never stored.
    pub code_hash: String,
    /// When the code was issued (UTC, `DOMAIN-7`).
    pub created_at: DateTime<Utc>,
    /// When the code stops working.
    pub expires_at: DateTime<Utc>,
    /// Wrong tries made against this code.
    pub attempts: i32,
    /// When the code was used, or killed by too many wrong tries.
    pub consumed_at: Option<DateTime<Utc>>,
}

impl LoginChallenge {
    /// A fresh challenge for `user_id`, issued at `now`.
    #[must_use]
    pub fn issue(user_id: UserId, code_hash: String, now: DateTime<Utc>) -> Self {
        Self {
            id: LoginChallengeId::new(uuid::Uuid::new_v4()),
            user_id,
            code_hash,
            created_at: now,
            expires_at: now + Duration::minutes(CODE_TTL_MINUTES),
            attempts: 0,
            consumed_at: None,
        }
    }

    /// Whether the code can still be accepted at `now`: not used, not
    /// expired, and not out of tries.
    #[must_use]
    pub fn is_open(&self, now: DateTime<Utc>) -> bool {
        self.consumed_at.is_none() && now < self.expires_at && self.attempts < MAX_ATTEMPTS
    }

    /// Seconds until another code may be sent, or `None` when one may be sent
    /// now.
    #[must_use]
    pub fn cooldown_remaining_secs(&self, now: DateTime<Utc>) -> Option<i64> {
        let ready_at = self.created_at + Duration::seconds(RESEND_COOLDOWN_SECS);
        (now < ready_at).then(|| (ready_at - now).num_seconds().max(1))
    }

    /// Record one wrong try; the challenge closes itself at [`MAX_ATTEMPTS`].
    pub fn record_wrong_attempt(&mut self, now: DateTime<Utc>) {
        self.attempts += 1;
        if self.attempts >= MAX_ATTEMPTS {
            self.consumed_at = Some(now);
        }
    }

    /// Mark the code used (single use).
    pub fn consume(&mut self, now: DateTime<Utc>) {
        self.consumed_at = Some(now);
    }
}

/// Whether `input` has the shape of a code: exactly [`CODE_DIGITS`] ASCII
/// digits once spaces are removed. Returns the normalized digits.
#[must_use]
pub fn normalize_code(input: &str) -> Option<String> {
    let digits: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    (digits.len() == CODE_DIGITS && digits.chars().all(|c| c.is_ascii_digit())).then_some(digits)
}

/// Whether a sign-in completed at `signed_in_at` (unix seconds) still holds
/// at `now`: under [`SIGNED_IN_HOURS`] old, and not in the future (a clock
/// or tampering anomaly fails closed). A session without the timestamp
/// (`None`) is not signed in.
#[must_use]
pub fn sign_in_is_current(signed_in_at: Option<i64>, now: DateTime<Utc>) -> bool {
    let Some(at) = signed_in_at.and_then(|secs| DateTime::<Utc>::from_timestamp(secs, 0)) else {
        return false;
    };
    at <= now + Duration::minutes(1) && now < at + Duration::hours(SIGNED_IN_HOURS)
}

/// Whether a session whose last activity was at `last_active_at` (unix seconds)
/// is still within the [`SESSION_IDLE_MINUTES`] inactivity window at `now`.
/// Missing or future timestamps fail closed.
#[must_use]
pub fn session_is_active(last_active_at: Option<i64>, now: DateTime<Utc>) -> bool {
    let Some(at) = last_active_at.and_then(|secs| DateTime::<Utc>::from_timestamp(secs, 0)) else {
        return false;
    };
    at <= now + Duration::minutes(1) && now < at + Duration::minutes(SESSION_IDLE_MINUTES)
}

/// An address with most of its local part hidden, for choosing where a code
/// goes: `zernst3@gmail.com` → `z•••3@gmail.com`. The domain stays readable
/// because it is what tells two of the owner's addresses apart.
#[must_use]
pub fn mask_email(address: &str) -> String {
    let Some((local, domain)) = address.trim().rsplit_once('@') else {
        return "•••".to_owned();
    };
    let chars: Vec<char> = local.chars().collect();
    let shown = match chars.as_slice() {
        [] => String::new(),
        [only] => only.to_string(),
        [first, .., last] if chars.len() > 3 => format!("{first}•••{last}"),
        [first, ..] => format!("{first}•••"),
    };
    format!("{shown}@{domain}")
}

/// Persistence for [`LoginChallenge`] rows (`REPO-1`).
#[async_trait::async_trait]
pub trait LoginChallengeRepository: Send + Sync {
    /// The user's most recently issued challenge, if any. Older challenges
    /// never count: issuing a new code supersedes them.
    async fn latest_for_user(
        &self,
        user_id: UserId,
    ) -> Result<Option<LoginChallenge>, RepositoryError>;

    /// Insert or update a challenge.
    async fn save(&self, challenge: &LoginChallenge) -> Result<(), RepositoryError>;
}

/// Sends a sign-in code. The recipient is always one of the configured
/// addresses, picked by position; request input never supplies an address.
#[async_trait::async_trait]
pub trait LoginCodeMailer: Send + Sync {
    /// Email `code`, valid for `valid_minutes`, to `to`.
    ///
    /// # Errors
    /// [`AuthError::LoginCodeDelivery`] when the message could not be sent.
    async fn send_login_code(
        &self,
        to: &str,
        code: &str,
        valid_minutes: i64,
    ) -> Result<(), AuthError>;
}

/// Produces sign-in codes from a cryptographically secure random source.
pub trait LoginCodeGenerator: Send + Sync {
    /// A uniformly random [`CODE_DIGITS`]-digit code (leading zeros kept).
    fn generate(&self) -> String;
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn at(min: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap() + Duration::minutes(min)
    }

    fn challenge() -> LoginChallenge {
        LoginChallenge::issue(UserId::new(uuid::Uuid::nil()), "h".to_owned(), at(0))
    }

    #[test]
    fn a_code_is_open_until_it_expires() {
        let c = challenge();
        assert!(c.is_open(at(9)));
        assert!(!c.is_open(at(CODE_TTL_MINUTES)));
    }

    #[test]
    fn five_wrong_tries_close_the_code() {
        let mut c = challenge();
        for _ in 0..MAX_ATTEMPTS - 1 {
            c.record_wrong_attempt(at(1));
            assert!(c.is_open(at(1)));
        }
        c.record_wrong_attempt(at(1));
        assert!(!c.is_open(at(1)));
    }

    #[test]
    fn a_used_code_is_closed() {
        let mut c = challenge();
        c.consume(at(1));
        assert!(!c.is_open(at(1)));
    }

    #[test]
    fn resend_waits_for_the_cooldown() {
        let c = challenge();
        assert_eq!(c.cooldown_remaining_secs(at(0)), Some(RESEND_COOLDOWN_SECS));
        assert_eq!(c.cooldown_remaining_secs(at(1)), None);
    }

    #[test]
    fn a_sign_in_lasts_24_hours_from_when_it_completed() {
        let start = at(0);
        let secs = Some(start.timestamp());
        assert!(sign_in_is_current(secs, start));
        assert!(sign_in_is_current(
            secs,
            start + Duration::hours(23) + Duration::minutes(59)
        ));
        assert!(!sign_in_is_current(
            secs,
            start + Duration::hours(SIGNED_IN_HOURS)
        ));
        assert!(!sign_in_is_current(None, start));
        assert!(
            !sign_in_is_current(secs, start - Duration::hours(1)),
            "future stamp fails closed"
        );
    }

    #[test]
    fn session_is_active_enforces_15_minute_idle_window() {
        let start = at(0);
        let secs = Some(start.timestamp());
        assert!(session_is_active(secs, start));
        assert!(session_is_active(
            secs,
            start + Duration::minutes(SESSION_IDLE_MINUTES - 1) + Duration::seconds(59)
        ));
        assert!(!session_is_active(
            secs,
            start + Duration::minutes(SESSION_IDLE_MINUTES)
        ));
        assert!(!session_is_active(None, start));
        assert!(
            !session_is_active(secs, start - Duration::minutes(5)),
            "future stamp fails closed"
        );
    }

    #[test]
    fn addresses_are_masked_but_their_domain_stays_readable() {
        assert_eq!(mask_email("zernst3@gmail.com"), "z•••3@gmail.com");
        assert_eq!(mask_email("zernst3@live.com"), "z•••3@live.com");
        assert_eq!(mask_email("abc@x.org"), "a•••@x.org");
        assert_eq!(mask_email("not-an-address"), "•••");
    }

    #[test]
    fn codes_are_six_digits_with_spaces_ignored() {
        assert_eq!(normalize_code(" 012 345 ").as_deref(), Some("012345"));
        assert_eq!(normalize_code("12345"), None);
        assert_eq!(normalize_code("12345a"), None);
        assert_eq!(normalize_code("1234567"), None);
    }
}
