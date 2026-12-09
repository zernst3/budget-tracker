//! Two-step sign-in server functions (`budget_domain::login_code`,
//! `BUDGET-AUTH-GATE-1`).
//!
//! 1. Prove who you are: a passkey
//!    ([`finish_passkey_authentication`](super::finish_passkey_authentication))
//!    or the password ([`start_password_signin`]).
//! 2. Prove you can read your mailbox: pick one of your addresses
//!    ([`send_login_code`]), then enter the code emailed there
//!    ([`finish_signin`]).
//!
//! Only step two writes a signed-in session, and it lasts 24 hours from then.
//! Every failure is the same opaque 401: nothing says which check failed or
//! whether the account exists.

use dioxus::prelude::*;

/// What happened to the emailed code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CodeEmail {
    /// A code was emailed.
    Sent,
    /// A code went out under a minute ago; it still works.
    CoolingDown {
        /// Seconds until another can be sent.
        retry_after_secs: i64,
    },
    /// Sending failed; another can be requested.
    Failed,
    /// Email codes are not set up on this server (local runs only).
    Off,
}

/// The answer to step one (and to each send): step two is due.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SecondStep {
    /// The addresses a code can go to, masked (`z•••3@gmail.com`), in a fixed
    /// order. The client picks one by position, never by address.
    pub destinations: Vec<String>,
    /// What happened to the emailed code; `None` until one is sent (the
    /// owner picks an address first when there are several).
    pub email: Option<CodeEmail>,
    /// Which destination the code went to, by position.
    pub sent_to: Option<usize>,
}

/// Step one by password. Emails a code on success.
///
/// # Errors
/// - `401` (opaque) on an unknown email or wrong password.
/// - `500` on a server fault.
#[server]
pub async fn start_password_signin(
    email: String,
    password: String,
) -> Result<SecondStep, ServerFnError> {
    use dioxus::fullstack::FullstackContext;
    use dioxus::fullstack::axum::Extension;
    use tower_sessions::Session;

    use budget_domain::auth::AuthError;

    use crate::server_state::AppState;
    use crate::server_state::signin::{SigninState, begin_second_step};
    use crate::services::gate::unauthorized;

    let Extension(state) = FullstackContext::extract::<Extension<AppState>, _>()
        .await
        .map_err(|_| ServerFnError::new("server state unavailable"))?;
    let signin = SigninState::extract().await?;
    let session = FullstackContext::extract::<Session, _>()
        .await
        .map_err(|_| ServerFnError::new("session unavailable"))?;

    let user_id = match state.auth.verify_password(email.trim(), &password).await {
        Ok(id) => id,
        Err(AuthError::InvalidCredentials) => return Err(unauthorized()),
        Err(_) => return Err(ServerFnError::new("sign-in failed")),
    };
    begin_second_step(&session, &signin, user_id).await
}

/// Email a code for the sign-in in progress to the address at position
/// `destination` of [`SecondStep::destinations`] (once a minute at most).
///
/// # Errors
/// - `401` when no sign-in is in progress (or it expired).
/// - `400` for a position that names no address.
/// - `500` on a server fault.
#[server]
pub async fn send_login_code(destination: u32) -> Result<SecondStep, ServerFnError> {
    use dioxus::fullstack::FullstackContext;
    use tower_sessions::Session;

    use crate::server_state::signin::{SigninState, open_pending, send_code};
    use crate::services::gate::unauthorized;

    let signin = SigninState::extract().await?;
    let session = FullstackContext::extract::<Session, _>()
        .await
        .map_err(|_| ServerFnError::new("session unavailable"))?;
    let now = chrono::Utc::now();
    let pending = open_pending(&session, now)
        .await?
        .ok_or_else(unauthorized)?;
    let destination = usize::try_from(destination).unwrap_or(usize::MAX);
    send_code(&signin, pending.user_id, destination, now).await
}

/// Step two: the emailed code. On success the
/// session is signed in for 24 hours (and its id rotated).
///
/// # Errors
/// - `401` (opaque) for a wrong, expired or used code, or no sign-in in
///   progress. After five wrong codes, step one must be repeated.
/// - `500` on a server fault.
#[server]
pub async fn finish_signin(code: String) -> Result<(), ServerFnError> {
    use dioxus::fullstack::FullstackContext;
    use tower_sessions::Session;

    use budget_domain::auth::AuthError;

    use crate::server_state::signin::{SESSION_PENDING_SIGNIN_KEY, SigninState, open_pending};
    use crate::services::gate::unauthorized;

    let signin = SigninState::extract().await?;
    let session = FullstackContext::extract::<Session, _>()
        .await
        .map_err(|_| ServerFnError::new("session unavailable"))?;
    let now = chrono::Utc::now();
    let mut pending = open_pending(&session, now)
        .await?
        .ok_or_else(unauthorized)?;

    match signin.codes.verify(pending.user_id, &code, now).await {
        Ok(()) => {}
        Err(AuthError::InvalidCredentials) => {
            // Count it against this sign-in too, so codes cannot be guessed
            // without limit across resends.
            pending.wrong_tries += 1;
            session
                .insert(SESSION_PENDING_SIGNIN_KEY, pending)
                .await
                .map_err(|_| ServerFnError::new("session write failed"))?;
            return Err(unauthorized());
        }
        Err(_) => return Err(ServerFnError::new("sign-in failed")),
    }

    session
        .remove::<crate::server_state::signin::PendingSignin>(SESSION_PENDING_SIGNIN_KEY)
        .await
        .map_err(|_| ServerFnError::new("session write failed"))?;
    budget_infrastructure::mark_signed_in(&session, pending.user_id, now)
        .await
        .map_err(|_| ServerFnError::new("session write failed"))?;
    session
        .cycle_id()
        .await
        .map_err(|_| ServerFnError::new("session rotation failed"))?;
    Ok(())
}
