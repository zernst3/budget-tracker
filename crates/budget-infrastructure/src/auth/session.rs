//! Postgres-backed server-side session store + cookie policy
//! (`SPEC §9.1`, `BUDGET-AUTH-GATE-1`).
//!
//! Sessions are server-side: the cookie carries only an opaque session id; the
//! session payload (the authenticated `user_id`) lives in Postgres. This is what
//! lets sessions survive scale-to-zero cold starts (`SPEC §9.1`) — the Container
//! App can be evicted and resurrected and the session is still valid because its
//! state is in the database, not in process memory.
//!
//! The store is `tower-sessions-sqlx-store`'s `PostgresStore`, which **owns its
//! own table** (`tower_sessions.session`) and migrates it itself
//! ([`PostgresStore::migrate`]); that is why the app schema migration (m0002)
//! does not define a session table (`SPEC §5`: "the store manages its own
//! table").
//!
//! ## Cookie policy (`SPEC §9.1`)
//!
//! - `Secure` — only sent over HTTPS (Container Apps managed TLS; insecure
//!   ingress disabled).
//! - `HttpOnly` — never readable from JavaScript (XSS cannot exfiltrate it).
//! - `SameSite=Strict` — never sent on cross-site requests (CSRF defense).
//!
//! The cookie name is intentionally generic (`id`) so it does not advertise the
//! framework. Session creation on login, validation, rotation, and destruction
//! on logout are driven by the service layer
//! ([`crate::auth::AuthService`]) through the `tower_sessions::Session` handle the
//! [`SessionManagerLayer`] injects per request.

use std::sync::Arc;

use chrono::{DateTime, Utc};

use tower_sessions::cookie::SameSite;
use tower_sessions::cookie::time::Duration;
use tower_sessions::{Expiry, Session, SessionManagerLayer};
use tower_sessions_sqlx_store::PostgresStore;

use budget_domain::auth::AuthError;
use budget_domain::ids::UserId;
use budget_domain::login_code::{session_is_active, sign_in_is_current};

/// The session payload key under which the authenticated user id is stored.
///
/// `AuthedUser` reads this key; only the login path writes it. Because the
/// payload lives server-side, this key never appears in the cookie.
pub const SESSION_USER_ID_KEY: &str = "auth.user_id";

/// The session payload key holding when the sign-in completed (unix seconds).
/// A sign-in lasts [`budget_domain::login_code::SIGNED_IN_HOURS`] from this
/// moment, however active the session is; a session without it is not signed
/// in. Written only by [`mark_signed_in`], together with the user id.
pub const SESSION_SIGNED_IN_AT_KEY: &str = "auth.signed_in_at";

/// The session payload key holding the last authenticated activity timestamp
/// (unix seconds). Idle sessions older than
/// [`budget_domain::login_code::SESSION_IDLE_MINUTES`] are refused and flushed.
pub const SESSION_LAST_ACTIVE_AT_KEY: &str = "auth.last_active_at";

/// Minimum elapsed seconds before refreshing [`SESSION_LAST_ACTIVE_AT_KEY`] in
/// Postgres so rapid bursts of requests do not write the session row repeatedly.
const IDLE_TOUCH_THROTTLE_SECS: i64 = 30;

/// The session cookie name. Deliberately generic (does not name the framework).
const COOKIE_NAME: &str = "id";

/// Cookie and store lifetime after the last request. The signed-in limit
/// itself is absolute and checked by [`signed_in_user`]; this only clears out
/// idle sessions (including half-finished sign-ins) in the same window.
const SESSION_IDLE_HOURS: i64 = 24;

/// Configuration for the session cookie policy (`SPEC §9.1`).
///
/// Defaults are the secure production policy. `secure` is exposed so a local
/// (HTTP) dev/test harness can run without HTTPS; it MUST be `true` in any
/// deployed environment.
#[derive(Debug, Clone)]
pub struct SessionLayerConfig {
    /// `Secure` cookie attribute (HTTPS-only). MUST be `true` in production.
    pub secure: bool,
}

impl Default for SessionLayerConfig {
    fn default() -> Self {
        Self { secure: true }
    }
}

/// Build the [`SessionManagerLayer`] over a Postgres store, applying the secure
/// cookie policy (`SPEC §9.1`).
///
/// The caller supplies the sqlx [`PgPool`](sqlx::PgPool) (obtained from the
/// `SeaORM` connection via `get_postgres_connection_pool`). This function runs the
/// store's own migration so its session table exists, then returns the layer to
/// mount on the router in the frontend phase.
///
/// # Errors
/// [`AuthError::SessionStore`] if the store's table migration fails.
pub async fn build_session_layer(
    pool: sqlx::PgPool,
    config: &SessionLayerConfig,
) -> Result<SessionManagerLayer<PostgresStore>, AuthError> {
    let store = PostgresStore::new(pool);
    // The store owns + migrates its own table (SPEC §5 / §9.1).
    store
        .migrate()
        .await
        .map_err(|e| AuthError::SessionStore(format!("session-store migrate: {e}")))?;

    let layer = SessionManagerLayer::new(store)
        .with_name(COOKIE_NAME)
        .with_secure(config.secure)
        .with_http_only(true)
        .with_same_site(SameSite::Strict)
        .with_path("/")
        .with_expiry(Expiry::OnInactivity(Duration::hours(SESSION_IDLE_HOURS)));
    Ok(layer)
}

/// The authenticated-user value persisted in the session payload.
///
/// Stored under [`SESSION_USER_ID_KEY`]. A newtype so the session read/write is
/// strongly typed (rather than threading a bare `Uuid`/string).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionUser {
    /// The authenticated user id.
    pub user_id: UserId,
}

impl SessionUser {
    /// Wrap an authenticated [`UserId`] for storage in the session.
    #[must_use]
    pub fn new(user_id: UserId) -> Self {
        Self { user_id }
    }
}

/// Record a completed sign-in: the user id and the moment it completed. The
/// only writer of [`SESSION_USER_ID_KEY`] / [`SESSION_SIGNED_IN_AT_KEY`]; the
/// caller rotates the session id afterwards (fixation).
///
/// # Errors
/// [`AuthError::SessionStore`] if the session cannot be written.
pub async fn mark_signed_in(
    session: &Session,
    user_id: UserId,
    now: DateTime<Utc>,
) -> Result<(), AuthError> {
    session
        .insert(SESSION_USER_ID_KEY, user_id)
        .await
        .map_err(|e| AuthError::SessionStore(format!("session write: {e}")))?;
    session
        .insert(SESSION_SIGNED_IN_AT_KEY, now.timestamp())
        .await
        .map_err(|e| AuthError::SessionStore(format!("session write: {e}")))?;
    session
        .insert(SESSION_LAST_ACTIVE_AT_KEY, now.timestamp())
        .await
        .map_err(|e| AuthError::SessionStore(format!("session write: {e}")))
}

/// The signed-in user of `session` at `now`, or `None` when it is not signed
/// in, its sign-in is older than
/// [`SIGNED_IN_HOURS`](budget_domain::login_code::SIGNED_IN_HOURS), or it has
/// been idle for at least
/// [`SESSION_IDLE_MINUTES`](budget_domain::login_code::SESSION_IDLE_MINUTES).
/// A stale or idle sign-in is erased so the session cannot be revived.
///
/// # Errors
/// [`AuthError::SessionStore`] if the session cannot be read or cleared.
pub async fn signed_in_user(
    session: &Session,
    now: DateTime<Utc>,
) -> Result<Option<UserId>, AuthError> {
    let user_id: Option<UserId> = session
        .get(SESSION_USER_ID_KEY)
        .await
        .map_err(|e| AuthError::SessionStore(format!("session read: {e}")))?;
    let Some(user_id) = user_id else {
        return Ok(None);
    };
    let signed_in_at: Option<i64> = session
        .get(SESSION_SIGNED_IN_AT_KEY)
        .await
        .map_err(|e| AuthError::SessionStore(format!("session read: {e}")))?;
    let last_active_at: Option<i64> = session
        .get(SESSION_LAST_ACTIVE_AT_KEY)
        .await
        .map_err(|e| AuthError::SessionStore(format!("session read: {e}")))?;
    if sign_in_is_current(signed_in_at, now) && session_is_active(last_active_at, now) {
        if last_active_at.is_none_or(|ts| now.timestamp() - ts >= IDLE_TOUCH_THROTTLE_SECS) {
            session
                .insert(SESSION_LAST_ACTIVE_AT_KEY, now.timestamp())
                .await
                .map_err(|e| AuthError::SessionStore(format!("session write: {e}")))?;
        }
        return Ok(Some(user_id));
    }
    session
        .flush()
        .await
        .map_err(|e| AuthError::SessionStore(format!("session clear: {e}")))?;
    Ok(None)
}

/// Build the [`Arc`]'d Postgres store directly (without the layer), for callers
/// that wire the layer themselves but still want the store migrated.
///
/// # Errors
/// [`AuthError::SessionStore`] if the store's table migration fails.
pub async fn build_migrated_store(pool: sqlx::PgPool) -> Result<Arc<PostgresStore>, AuthError> {
    let store = PostgresStore::new(pool);
    store
        .migrate()
        .await
        .map_err(|e| AuthError::SessionStore(format!("session-store migrate: {e}")))?;
    Ok(Arc::new(store))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::expect_used)]

    use super::{SESSION_USER_ID_KEY, SessionLayerConfig, SessionUser};
    use budget_domain::ids::UserId;

    #[test]
    fn default_cookie_policy_is_secure() {
        // The production default must be Secure (HTTPS-only). A test/dev harness
        // explicitly opts out; nothing else may.
        assert!(SessionLayerConfig::default().secure);
    }

    #[test]
    fn session_user_round_trips_through_serde() {
        let u = SessionUser::new(UserId::generate());
        let json = serde_json::to_string(&u).expect("serialize");
        let back: SessionUser = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(u, back);
    }

    #[test]
    fn session_user_id_key_is_not_advertised_in_cookie() {
        // The payload key lives server-side; it is a constant, never the cookie
        // name. Guard against accidentally naming the cookie after the payload.
        assert_ne!(SESSION_USER_ID_KEY, super::COOKIE_NAME);
    }
}
