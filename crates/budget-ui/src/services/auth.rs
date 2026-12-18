//! Authentication server functions: login, logout, and the current-user probe
//! (`BUDGET-AUTH-GATE-1`, `SPEC §9.1`, `D1`, `RUST-DIOXUS-9`).
//!
//! Signing in is two steps (see [`super::signin`]); this module holds the
//! local one-click sign-in, [`logout`], which destroys the session, and [`current_user`] is a minimal GATED data server
//! function demonstrating the [`require_authed_user`](super::gate::require_authed_user)
//! pattern every future data path follows.
//!
//! There is no signup server function: the single user is provisioned out of
//! band (the `provision-user` CLI), `SPEC §9`.
//!
//! The login/logout/session-write mechanics are server-only; the `#[server]`
//! macro generates the client-side call so the login view can invoke them over
//! the wire.

use dioxus::prelude::*;

/// Whether local passwordless sign-in is on (`LOCAL_LOGIN=1`, local runs only).
///
/// Unauthenticated by design: it reveals only whether the one-click button should
/// render. `false` on any deployment (the mode refuses to start there).
///
/// # Errors
/// Never in practice; the signature is the server-function contract.
#[server]
pub async fn local_login_available() -> Result<bool, ServerFnError> {
    Ok(crate::server_state::LocalLoginState::try_extract()
        .await
        .is_some())
}

/// One-click sign-in as the single provisioned user, with no password or TOTP.
///
/// Only works when the server was started with `LOCAL_LOGIN=1`, which also binds
/// it to `127.0.0.1` (only this computer can connect) and refuses to start inside
/// a deployed container. Establishes the same 24-hour signed-in session as
/// [`finish_signin`](super::finish_signin).
///
/// # Errors
/// - `403` when local sign-in is off (every deployment).
/// - `500` if the session store fails.
#[server]
pub async fn local_login() -> Result<(), ServerFnError> {
    use dioxus::fullstack::FullstackContext;
    use tower_sessions::Session;

    use crate::server_state::LocalLoginState;

    let Some(local) = LocalLoginState::try_extract().await else {
        return Err(ServerFnError::ServerError {
            message: "local sign-in is not enabled".to_owned(),
            code: 403,
            details: None,
        });
    };
    let session = FullstackContext::extract::<Session, _>()
        .await
        .map_err(|_| ServerFnError::new("session unavailable"))?;
    budget_infrastructure::mark_signed_in(&session, local.user_id, chrono::Utc::now())
        .await
        .map_err(|_| ServerFnError::new("session write failed"))?;
    session
        .cycle_id()
        .await
        .map_err(|_| ServerFnError::new("session rotation failed"))?;
    Ok(())
}

/// Destroy the current session (`BUDGET-AUTH-GATE-1`).
///
/// Idempotent: logging out without a session is a no-op success. After this the
/// session cookie no longer authenticates any request (the server-side session
/// is gone), so the gate 401s every subsequent gated call.
///
/// # Errors
///
/// `500` only if the session store fails to delete the session.
#[server]
pub async fn logout() -> Result<(), ServerFnError> {
    use dioxus::fullstack::FullstackContext;
    use tower_sessions::Session;

    let session = FullstackContext::extract::<Session, _>()
        .await
        .map_err(|_| ServerFnError::new("session unavailable"))?;
    session
        .delete()
        .await
        .map_err(|_| ServerFnError::new("logout failed"))?;
    Ok(())
}

/// The authenticated user's email — a minimal GATED data server function
/// (`BUDGET-AUTH-GATE-1`).
///
/// This is the reference example for every future data path: it calls
/// [`require_authed_user`](super::gate::require_authed_user) FIRST and returns
/// only data scoped to that authenticated user. Called unauthenticated, it 401s
/// and reaches no data — proving the gate is wired, not just defined.
///
/// # Errors
///
/// `401` (via the gate) when there is no valid authenticated session.
#[server]
pub async fn current_user() -> Result<String, ServerFnError> {
    use crate::services::gate::require_authed_user;

    // GATE FIRST — no data is read before this returns Ok.
    let user = require_authed_user().await?;
    // Data scoped to the authenticated user (SPEC §9.1 defense in depth).
    Ok(user.user().email.as_str().to_owned())
}

/// Whether `err` is an HTTP `401 Unauthorized` rejection from the auth gate.
///
/// Used by the authenticated layout and page views to automatically sign out
/// and return to `Route::Login` when a 24-hour session has expired, without
/// signing out on transient `500`/`503` or validation errors.
#[must_use]
pub fn is_unauthorized_error(err: &ServerFnError) -> bool {
    matches!(err, ServerFnError::ServerError { code: 401, .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_http_401_triggers_auto_signout() {
        let unauth = ServerFnError::ServerError {
            message: "unauthorized".to_owned(),
            code: 401,
            details: None,
        };
        assert!(is_unauthorized_error(&unauth));

        for code in [400_u16, 403, 404, 409, 500, 503] {
            let err = ServerFnError::ServerError {
                message: "other".to_owned(),
                code,
                details: None,
            };
            assert!(
                !is_unauthorized_error(&err),
                "HTTP {code} must not trigger auto-signout"
            );
        }
        assert!(!is_unauthorized_error(&ServerFnError::new(
            "network timeout"
        )));
    }
}
