//! The login view — the only unauthenticated affordance (`BUDGET-AUTH-GATE-1`:
//! no public signup, the site exposes only a login).
//!
//! Two sign-in paths (`SPEC §9.1`):
//! - **Password + mandatory TOTP** (the [`login`](crate::services::login) server
//!   function). The fallback factor; fully wired here.
//! - **Passkey / `WebAuthn`** (the day-to-day biometric path: Touch ID / Face ID /
//!   a phone passkey). "Sign in with passkey" resolves the account by the typed
//!   email, runs the browser ceremony
//!   ([`authenticate_passkey_ceremony`](crate::components::webauthn::authenticate_passkey_ceremony)),
//!   and establishes the session through the finish server function.
//!
//! Both establish the same server-side session and navigate to the budget view.
//! On failure each shows a single opaque error (anti-enumeration: the server
//! returns the same 401 for every credential failure / unknown account, so the UI
//! cannot say which factor was wrong or whether the account exists). Styled via
//! the `.auth-*` classes in `app.css` (centered card on a slate backdrop); the
//! TOTP-enrollment QR flow lives on the authenticated `/account` screen
//! ([`crate::views::AccountView`]).

use dioxus::prelude::*;

use crate::Route;
use crate::components::webauthn::authenticate_passkey_ceremony;
use crate::services::{
    LoginRequest, finish_passkey_authentication, local_login, local_login_available, login,
    start_passkey_authentication,
};

/// Login page.
///
/// Manual QA required (checker-poor half) for the passkey path against a real
/// authenticator.
#[component]
#[must_use]
pub fn Login() -> Element {
    // Raw form text held in signals (RUST-DIOXUS-3). The domain validates the
    // email shape server-side; the UI does not re-implement validation
    // (RUST-DIOXUS-13).
    let mut email = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut totp_code = use_signal(String::new);
    // None = no attempt yet; Some(true) = in flight; the error string is shown
    // verbatim from the server's opaque rejection.
    let mut error = use_signal(|| Option::<String>::None);
    let mut submitting = use_signal(|| false);

    let nav = use_navigator();

    // Local passwordless sign-in (`LOCAL_LOGIN=1`, local runs only): when on, the
    // page shows a single one-click button instead of the password/TOTP form.
    let local_mode = use_resource(|| async { local_login_available().await });
    let is_local_mode = matches!(&*local_mode.read(), Some(Ok(true)));
    let on_local = move |_| {
        spawn(async move {
            submitting.set(true);
            error.set(None);
            match local_login().await {
                Ok(()) => {
                    nav.push(Route::LedgerView {});
                }
                Err(_) => error.set(Some("Local sign-in is not available.".to_owned())),
            }
            submitting.set(false);
        });
    };

    let on_submit = move |evt: FormEvent| {
        evt.prevent_default();
        // Fire-and-await the login server call (RUST-DIOXUS-6: this is a
        // mutation, driven by spawn, not use_resource which is for displayed
        // data).
        spawn(async move {
            submitting.set(true);
            error.set(None);
            let request = LoginRequest {
                email: email.read().clone(),
                password: password.read().clone(),
                totp_code: totp_code.read().clone(),
            };
            match login(request).await {
                Ok(()) => {
                    // Session established; go to the gated budget view.
                    nav.push(Route::LedgerView {});
                }
                Err(_) => {
                    // Opaque: the server does not reveal which factor failed.
                    error.set(Some("Invalid email, password, or code.".to_owned()));
                }
            }
            submitting.set(false);
        });
    };

    // The passkey (biometric) sign-in path. Uses the typed email to resolve which
    // credentials to challenge (non-discoverable WebAuthn), runs the browser
    // ceremony, then finishes server-side to establish the session.
    let on_passkey = move |_| {
        spawn(async move {
            submitting.set(true);
            error.set(None);
            let typed_email = email.read().clone();
            let result = async {
                // 1. Server issues the challenge for this account's credentials.
                let options = start_passkey_authentication(typed_email)
                    .await
                    .map_err(|_| "No passkey is available for that email.".to_owned())?;
                // 2. The browser runs the OS biometric ceremony.
                let assertion = authenticate_passkey_ceremony(options).await?;
                // 3. The server verifies the assertion and writes the session.
                finish_passkey_authentication(assertion)
                    .await
                    .map_err(|_| "Passkey sign-in failed.".to_owned())?;
                Ok::<(), String>(())
            }
            .await;
            match result {
                Ok(()) => {
                    nav.push(Route::LedgerView {});
                }
                Err(message) => error.set(Some(message)),
            }
            submitting.set(false);
        });
    };

    rsx! {
        main { class: "auth-page",
            div { class: "auth-card",
                div { class: "auth-card__brand",
                    span { class: "auth-card__logo", "$" }
                    h1 { class: "auth-card__title", "Budget Tracker" }
                }
                if is_local_mode {
                    p { class: "auth-card__subtitle",
                        "Local mode: this server only accepts connections from this computer, so no password is needed." }
                    button {
                        class: "auth-btn auth-btn--primary",
                        r#type: "button",
                        disabled: submitting(),
                        onclick: on_local,
                        if submitting() { "Signing in…" } else { "Sign in" }
                    }
                } else {
                p { class: "auth-card__subtitle", "Sign in to continue." }

                // method="post" is defense-in-depth: if the client bundle has not
                // hydrated yet, a native submit must POST credentials in the body,
                // never fall back to a GET that puts email/password/TOTP in the URL
                // query string (where they leak into logs, history, and referers).
                form { class: "auth-form", method: "post", onsubmit: on_submit,
                    div { class: "auth-field",
                        label { class: "auth-field__label", r#for: "login-email", "Email" }
                        input {
                            id: "login-email",
                            class: "auth-field__input",
                            r#type: "email",
                            name: "email",
                            autocomplete: "username",
                            value: "{email}",
                            oninput: move |e| email.set(e.value()),
                        }
                    }
                    div { class: "auth-field",
                        label { class: "auth-field__label", r#for: "login-password", "Password" }
                        input {
                            id: "login-password",
                            class: "auth-field__input",
                            r#type: "password",
                            name: "password",
                            autocomplete: "current-password",
                            value: "{password}",
                            oninput: move |e| password.set(e.value()),
                        }
                    }
                    div { class: "auth-field",
                        label { class: "auth-field__label", r#for: "login-totp", "Authenticator code" }
                        input {
                            id: "login-totp",
                            class: "auth-field__input",
                            r#type: "text",
                            name: "totp",
                            inputmode: "numeric",
                            autocomplete: "one-time-code",
                            value: "{totp_code}",
                            oninput: move |e| totp_code.set(e.value()),
                        }
                    }
                    button {
                        class: "auth-btn auth-btn--primary",
                        r#type: "submit",
                        disabled: submitting(),
                        if submitting() { "Signing in…" } else { "Sign in" }
                    }
                }

                // Passkey (biometric) sign-in. Uses the email typed above to
                // resolve the account; the OS handles the fingerprint / face prompt.
                div { class: "auth-divider", "or" }
                button {
                    class: "auth-btn auth-btn--secondary",
                    r#type: "button",
                    disabled: submitting(),
                    onclick: on_passkey,
                    "Sign in with passkey"
                }
                }

                if let Some(message) = error() {
                    p { class: "auth-error", role: "alert", "{message}" }
                }
            }
        }
    }
}
