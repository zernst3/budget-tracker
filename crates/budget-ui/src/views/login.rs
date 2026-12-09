//! The login view — the only unauthenticated affordance (`BUDGET-AUTH-GATE-1`:
//! no public signup, the site exposes only a login).
//!
//! Signing in is two steps ([`crate::services::signin`]):
//!
//! 1. **Who you are.** A passkey (Face ID / Touch ID / a phone passkey, the
//!    everyday path) or the password. The passkey resolves the account by the
//!    typed email and runs the browser ceremony
//!    ([`authenticate_passkey_ceremony`]).
//! 2. **The code.** The 6-digit code just emailed to the account's mailbox, or
//!    the authenticator app's current code. Success signs in for 24 hours.
//!
//! Every rejection is a single opaque message (the server returns the same 401
//! for every failure). Built for a phone first: 16px inputs (no iOS zoom),
//! 44px tap targets, the numeric keypad and one-time-code autofill for the
//! code. Styled via the `.auth-*` classes in `app.css`. Passkey and
//! authenticator setup live on the authenticated `/account` screen.

use dioxus::prelude::*;

use crate::Route;
use crate::components::webauthn::authenticate_passkey_ceremony;
use crate::services::{
    CodeEmail, SecondStep, finish_passkey_authentication, finish_signin, local_login,
    local_login_available, resend_login_code, start_passkey_authentication, start_password_signin,
};

/// Wrong codes allowed before the server makes you start over (mirrors
/// `budget_domain::login_code::MAX_ATTEMPTS`, which the client cannot import).
const MAX_CODE_TRIES: u32 = 5;

/// Which step the screen shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Passkey or password.
    Identify,
    /// The emailed or authenticator code; holds what happened to the email.
    Code(CodeEmail),
}

/// The line under "Enter your code", from what happened to the email.
fn code_prompt(email: CodeEmail) -> &'static str {
    match email {
        CodeEmail::Sent => "We emailed you a 6-digit code. It works once, for 10 minutes.",
        CodeEmail::CoolingDown { .. } => {
            "A code was emailed less than a minute ago. Use that one, or wait a moment to send another."
        }
        CodeEmail::Failed => {
            "The email could not be sent. Enter the code from your authenticator app instead."
        }
        CodeEmail::Off => "Enter the code from your authenticator app.",
    }
}

/// Login page.
///
/// Manual QA required (checker-poor half) for the passkey path against a real
/// authenticator.
#[component]
#[must_use]
pub fn Login() -> Element {
    // Raw form text held in signals (RUST-DIOXUS-3). Validation is server-side
    // (RUST-DIOXUS-13).
    let mut email = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut code = use_signal(String::new);
    let mut step = use_signal(|| Step::Identify);
    let mut wrong_tries = use_signal(|| 0_u32);
    let mut notice = use_signal(|| Option::<String>::None);
    let mut error = use_signal(|| Option::<String>::None);
    let mut submitting = use_signal(|| false);

    let nav = use_navigator();

    // Step one passed: show the code step.
    let mut go_to_code = move |second: SecondStep| {
        code.set(String::new());
        password.set(String::new());
        wrong_tries.set(0);
        notice.set(None);
        step.set(Step::Code(second.email));
    };

    // Local passwordless sign-in (`LOCAL_LOGIN=1`, local runs only).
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

    // Step one by passkey (RUST-DIOXUS-6: a mutation, driven by spawn).
    let on_passkey = move |_| {
        spawn(async move {
            submitting.set(true);
            error.set(None);
            let typed_email = email.read().trim().to_owned();
            let result = async {
                if typed_email.is_empty() {
                    return Err("Enter your email first.".to_owned());
                }
                let options = start_passkey_authentication(typed_email)
                    .await
                    .map_err(|_| "No passkey is available for that email.".to_owned())?;
                let assertion = authenticate_passkey_ceremony(options).await?;
                finish_passkey_authentication(assertion)
                    .await
                    .map_err(|_| "Passkey sign-in failed.".to_owned())
            }
            .await;
            match result {
                Ok(second) => go_to_code(second),
                Err(message) => error.set(Some(message)),
            }
            submitting.set(false);
        });
    };

    // Step one by password.
    let on_password = move |evt: FormEvent| {
        evt.prevent_default();
        spawn(async move {
            submitting.set(true);
            error.set(None);
            let (e, p) = (email.read().clone(), password.read().clone());
            match start_password_signin(e, p).await {
                Ok(second) => go_to_code(second),
                Err(_) => error.set(Some("Wrong email or password.".to_owned())),
            }
            submitting.set(false);
        });
    };

    // Step two.
    let on_code = move |evt: FormEvent| {
        evt.prevent_default();
        spawn(async move {
            submitting.set(true);
            error.set(None);
            let typed = code.read().clone();
            match finish_signin(typed).await {
                Ok(()) => {
                    nav.push(Route::LedgerView {});
                }
                Err(_) => {
                    let tries = wrong_tries() + 1;
                    wrong_tries.set(tries);
                    code.set(String::new());
                    if tries >= MAX_CODE_TRIES {
                        step.set(Step::Identify);
                        error.set(Some("Too many wrong codes. Sign in again.".to_owned()));
                    } else {
                        error.set(Some(
                            "That code didn't work. It may have expired; you can send a new one."
                                .to_owned(),
                        ));
                    }
                }
            }
            submitting.set(false);
        });
    };

    let on_resend = move |_| {
        spawn(async move {
            submitting.set(true);
            error.set(None);
            match resend_login_code().await {
                Ok(second) => {
                    step.set(Step::Code(second.email));
                    notice.set(match second.email {
                        CodeEmail::Sent => Some("A new code is on its way.".to_owned()),
                        CodeEmail::CoolingDown { retry_after_secs } => Some(format!(
                            "Please wait {retry_after_secs} seconds before sending another."
                        )),
                        CodeEmail::Failed | CodeEmail::Off => None,
                    });
                }
                Err(_) => {
                    step.set(Step::Identify);
                    error.set(Some("That sign-in expired. Please start again.".to_owned()));
                }
            }
            submitting.set(false);
        });
    };

    let on_start_over = move |_| {
        error.set(None);
        notice.set(None);
        code.set(String::new());
        step.set(Step::Identify);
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
                } else if let Step::Code(email_status) = step() {
                    p { class: "auth-card__subtitle", "{code_prompt(email_status)}" }
                    // method="post": an unhydrated native submit must never GET
                    // the code into the URL.
                    form { class: "auth-form", method: "post", onsubmit: on_code,
                        div { class: "auth-field",
                            label { class: "auth-field__label", r#for: "login-code", "Code" }
                            input {
                                id: "login-code",
                                class: "auth-field__input auth-field__input--code",
                                r#type: "text",
                                name: "code",
                                inputmode: "numeric",
                                autocomplete: "one-time-code",
                                pattern: "[0-9 ]*",
                                maxlength: "7",
                                autofocus: true,
                                value: "{code}",
                                oninput: move |e| code.set(e.value()),
                            }
                        }
                        button {
                            class: "auth-btn auth-btn--primary",
                            r#type: "submit",
                            disabled: submitting(),
                            if submitting() { "Checking…" } else { "Sign in" }
                        }
                    }
                    p { class: "auth-note",
                        "Your authenticator app's code works here too. You'll stay signed in for 24 hours." }
                    div { class: "auth-actions",
                        if !matches!(email_status, CodeEmail::Off) {
                            button {
                                class: "auth-link",
                                r#type: "button",
                                disabled: submitting(),
                                onclick: on_resend,
                                "Send a new code"
                            }
                        }
                        button {
                            class: "auth-link",
                            r#type: "button",
                            disabled: submitting(),
                            onclick: on_start_over,
                            "Start over"
                        }
                    }
                    if let Some(message) = notice() {
                        p { class: "auth-notice", role: "status", "{message}" }
                    }
                } else {
                    p { class: "auth-card__subtitle", "Sign in to continue." }
                    div { class: "auth-field",
                        label { class: "auth-field__label", r#for: "login-email", "Email" }
                        input {
                            id: "login-email",
                            class: "auth-field__input",
                            r#type: "email",
                            name: "email",
                            autocomplete: "username webauthn",
                            autocapitalize: "none",
                            value: "{email}",
                            oninput: move |e| email.set(e.value()),
                        }
                    }
                    button {
                        class: "auth-btn auth-btn--primary auth-btn--spaced",
                        r#type: "button",
                        disabled: submitting(),
                        onclick: on_passkey,
                        if submitting() { "Waiting for your passkey…" } else { "Sign in with passkey" }
                    }

                    div { class: "auth-divider", "or use your password" }

                    // method="post": an unhydrated native submit must never GET
                    // the password into the URL.
                    form { class: "auth-form", method: "post", onsubmit: on_password,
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
                        button {
                            class: "auth-btn auth-btn--secondary",
                            r#type: "submit",
                            disabled: submitting(),
                            "Continue"
                        }
                    }
                }

                if let Some(message) = error() {
                    p { class: "auth-error", role: "alert", "{message}" }
                }
            }
        }
    }
}
