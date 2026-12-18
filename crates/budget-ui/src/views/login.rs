//! The login view — the only unauthenticated affordance (`BUDGET-AUTH-GATE-1`:
//! no public signup, the site exposes only a login).
//!
//! Signing in is two steps ([`crate::services::signin`]):
//!
//! 1. **Who you are.** A passkey (Face ID / Touch ID / a phone passkey, the
//!    everyday path) or the password. The passkey resolves the account by the
//!    typed email and runs the browser ceremony
//!    ([`authenticate_passkey_ceremony`]).
//! 2. **The code.** Pick one of your addresses (shown partly masked), then
//!    enter the 6-digit code emailed there. Success signs in for 24 hours.
//!
//! Every rejection is a single opaque message (the server returns the same 401
//! for every failure). Built for a phone first: 16px inputs (no iOS zoom),
//! 44px tap targets, the numeric keypad and one-time-code autofill for the
//! code. Styled via the `.auth-*` classes in `app.css`.

use dioxus::prelude::*;

use crate::components::desktop::{landing_route, use_desktop};
use crate::components::webauthn::authenticate_passkey_ceremony;
use crate::services::{
    CodeEmail, SecondStep, finish_passkey_authentication, finish_signin, local_login,
    local_login_available, send_login_code, start_passkey_authentication, start_password_signin,
};

/// Wrong codes allowed before the server makes you start over (mirrors
/// `budget_domain::login_code::MAX_ATTEMPTS`, which the client cannot import).
const MAX_CODE_TRIES: u32 = 5;

/// Which step the screen shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// Passkey or password.
    Identify,
    /// Pick the address the code goes to (masked addresses, in order).
    Choose(Vec<String>),
    /// Enter the code.
    Code {
        /// What happened to the email.
        email: CodeEmail,
        /// All masked addresses (to offer another one).
        destinations: Vec<String>,
        /// The position the code went to, if one was sent.
        sent_to: Option<usize>,
    },
}

impl Step {
    /// The step a server answer leads to.
    fn from_answer(second: SecondStep) -> Self {
        match second.email {
            None => Self::Choose(second.destinations),
            Some(email) => Self::Code {
                email,
                destinations: second.destinations,
                sent_to: second.sent_to,
            },
        }
    }
}

/// The line above the code field, from what happened to the email.
fn code_prompt(email: CodeEmail, address: &str) -> String {
    match email {
        CodeEmail::Sent => {
            format!("We emailed a 6-digit code to {address}. It works once, for 10 minutes.")
        }
        CodeEmail::CoolingDown { .. } => {
            "A code was emailed less than a minute ago. Use that one, or wait a moment to send another."
                .to_owned()
        }
        CodeEmail::Failed => format!("The email to {address} could not be sent. Try again."),
        CodeEmail::Off => "Sign-in codes are not set up on this server.".to_owned(),
    }
}

/// `localStorage` key holding the last-used sign-in email so returning visits
/// pre-fill the email field and can auto-prompt Touch ID / Face ID / fingerprint.
const LAST_EMAIL_STORAGE_KEY: &str = "budget_tracker_last_email";

/// Persist the last-used sign-in email to `localStorage` via `document::eval`
/// (`RUST-DIOXUS-15`; safe no-op if storage is unavailable).
fn save_email(raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let script = format!(
        "const val = await dioxus.recv(); try {{ window.localStorage.setItem('{LAST_EMAIL_STORAGE_KEY}', val); }} catch (_) {{}}"
    );
    let eval = document::eval(&script);
    let _ = eval.send(trimmed);
}

/// Login page.
///
/// Manual QA required (checker-poor half) for the passkey path against a real
/// authenticator.
#[component]
#[must_use]
pub fn Login() -> Element {
    // Raw form text held in signals (RUST-DIOXUS-3). Validation is server-side
    // (RUST-DIOXUS-13). Starts empty for SSR hydration, then pre-fills the
    // last-used email from `localStorage` on mount.
    let mut email = use_signal(String::new);
    let mut saved_email_loaded = use_signal(|| false);
    let mut password = use_signal(String::new);
    let mut code = use_signal(String::new);
    let mut step = use_signal(|| Step::Identify);
    let mut wrong_tries = use_signal(|| 0_u32);
    let mut notice = use_signal(|| Option::<String>::None);
    let mut error = use_signal(|| Option::<String>::None);
    let mut submitting = use_signal(|| false);
    let mut auto_prompted = use_signal(|| false);

    let nav = use_navigator();

    // The sign-in page starts a fresh desktop: whatever windows a previous
    // session left open are forgotten (sign-out, or a session that expired).
    let mut desktop = use_desktop();
    use_effect(move || desktop.clear());

    // Hydrate the remembered email from `localStorage` once on client mount.
    use_effect(move || {
        spawn(async move {
            let script = format!(
                "let v = ''; try {{ v = window.localStorage.getItem('{LAST_EMAIL_STORAGE_KEY}') || ''; }} catch (_) {{}} dioxus.send(v);"
            );
            let mut eval = document::eval(&script);
            if let Ok(saved) = eval.recv::<String>().await {
                let trimmed = saved.trim();
                if !trimmed.is_empty() && email.peek().trim().is_empty() {
                    email.set(trimmed.to_owned());
                }
            }
            saved_email_loaded.set(true);
        });
    });

    // Step one passed: choose an address (or, with one address, the code).
    let mut go_to_code = move |second: SecondStep| {
        code.set(String::new());
        password.set(String::new());
        wrong_tries.set(0);
        notice.set(None);
        step.set(Step::from_answer(second));
    };

    // Email a code to the address at `position` (also "Send a new code").
    let send_to = move |position: usize| {
        spawn(async move {
            submitting.set(true);
            error.set(None);
            let position_u32 = u32::try_from(position).unwrap_or(u32::MAX);
            if let Ok(second) = send_login_code(position_u32).await {
                notice.set(match second.email {
                    Some(CodeEmail::CoolingDown { retry_after_secs }) => Some(format!(
                        "Please wait {retry_after_secs} seconds before sending another."
                    )),
                    _ => None,
                });
                code.set(String::new());
                step.set(Step::from_answer(second));
            } else {
                step.set(Step::Identify);
                error.set(Some("That sign-in expired. Please start again.".to_owned()));
            }
            submitting.set(false);
        });
    };

    // Local passwordless sign-in (`LOCAL_LOGIN=1`, local runs only).
    let local_mode = use_resource(|| async { local_login_available().await });
    let is_local_mode = matches!(&*local_mode.read(), Some(Ok(true)));

    // Auto-prompt fingerprint / Face ID on mount when a saved email is already
    // filled in and we are not in local-login mode. If the browser requires a
    // user gesture or the user dismisses the biometric sheet, fall back
    // silently without showing an error banner so one tap triggers it.
    use_effect(move || {
        let not_local = matches!(&*local_mode.read(), Some(Ok(false)));
        if !not_local || !saved_email_loaded() || auto_prompted() {
            return;
        }
        let saved = email.peek().trim().to_owned();
        if saved.is_empty() {
            return;
        }
        auto_prompted.set(true);
        spawn(async move {
            submitting.set(true);
            let ok = async {
                let options = start_passkey_authentication(saved.clone()).await.ok()?;
                let assertion = authenticate_passkey_ceremony(options).await.ok()?;
                finish_passkey_authentication(assertion).await.ok()?;
                Some(())
            }
            .await
            .is_some();
            if ok {
                save_email(&saved);
                nav.push(landing_route());
            }
            submitting.set(false);
        });
    });

    let on_local = move |_| {
        spawn(async move {
            submitting.set(true);
            error.set(None);
            match local_login().await {
                Ok(()) => {
                    nav.push(landing_route());
                }
                Err(_) => error.set(Some("Local sign-in is not available.".to_owned())),
            }
            submitting.set(false);
        });
    };

    // Passkey sign-in (RUST-DIOXUS-6: a mutation, driven by spawn). A verified
    // biometric passkey signs straight in without an emailed code.
    let on_passkey = move |_| {
        spawn(async move {
            submitting.set(true);
            error.set(None);
            let typed_email = email.read().trim().to_owned();
            let result = async {
                if typed_email.is_empty() {
                    return Err("Enter your email first.".to_owned());
                }
                let options = start_passkey_authentication(typed_email.clone())
                    .await
                    .map_err(|_| "No passkey is available for that email.".to_owned())?;
                let assertion = authenticate_passkey_ceremony(options).await?;
                finish_passkey_authentication(assertion)
                    .await
                    .map_err(|_| "Passkey sign-in failed.".to_owned())
            }
            .await;
            match result {
                Ok(()) => {
                    save_email(&typed_email);
                    nav.push(landing_route());
                }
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
            match start_password_signin(e.clone(), p).await {
                Ok(second) => {
                    save_email(&e);
                    go_to_code(second);
                }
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
            if let Ok(()) = finish_signin(typed).await {
                nav.push(landing_route());
            } else {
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
                } else if let Step::Choose(destinations) = step() {
                    p { class: "auth-card__subtitle", "Where should we send your sign-in code?" }
                    div { class: "auth-form",
                        for (position, address) in destinations.iter().enumerate() {
                            button {
                                key: "{position}",
                                class: "auth-btn auth-btn--secondary",
                                r#type: "button",
                                disabled: submitting(),
                                onclick: move |_| {
                                    let send = send_to;
                                    send(position);
                                },
                                "Email {address}"
                            }
                        }
                    }
                    div { class: "auth-actions",
                        button {
                            class: "auth-link",
                            r#type: "button",
                            disabled: submitting(),
                            onclick: on_start_over,
                            "Start over"
                        }
                    }
                } else if let Step::Code { email: email_status, destinations, sent_to } = step() {
                    p { class: "auth-card__subtitle",
                        {code_prompt(email_status, sent_to.and_then(|i| destinations.get(i)).map_or("your address", String::as_str))}
                    }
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
                    p { class: "auth-note", "You'll stay signed in for 24 hours." }
                    div { class: "auth-actions",
                        if let Some(position) = sent_to {
                            button {
                                class: "auth-link",
                                r#type: "button",
                                disabled: submitting(),
                                onclick: move |_| {
                                    let send = send_to;
                                    send(position);
                                },
                                "Send a new code"
                            }
                        }
                        if destinations.len() > 1 {
                            button {
                                class: "auth-link",
                                r#type: "button",
                                disabled: submitting(),
                                onclick: move |_| {
                                    error.set(None);
                                    notice.set(None);
                                    step.set(Step::Choose(destinations.clone()));
                                },
                                "Use another address"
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
                    p { class: "auth-card__subtitle", "Sign in with fingerprint / Face ID, or use your password." }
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
