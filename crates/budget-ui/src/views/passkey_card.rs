//! The "Passkeys" card on the settings page: list this account's passkeys and
//! add one on the current device (`BUDGET-AUTH-GATE-1`, `SPEC §9.1`).
//!
//! Adding runs the browser's passkey prompt
//! ([`register_passkey_ceremony`]) between the gated start and finish server
//! functions. Passkeys are bound to the site's domain, so one added on
//! `localhost` does not work on the deployed address.

use dioxus::prelude::*;

use crate::components::webauthn::register_passkey_ceremony;
use crate::services::{finish_passkey_registration, list_passkeys, start_passkey_registration};

/// Settings card listing passkeys with an "Add a passkey" button.
#[component]
#[must_use]
pub fn PasskeyCard() -> Element {
    let mut refresh = use_signal(|| 0_u32);
    let passkeys = use_resource(move || async move {
        let _ = refresh();
        list_passkeys().await
    });
    let mut adding = use_signal(|| false);
    let mut banner = use_signal(|| Option::<Result<String, String>>::None);

    let on_add = move |_| {
        spawn(async move {
            adding.set(true);
            banner.set(None);
            let result = async {
                let options = start_passkey_registration()
                    .await
                    .map_err(|_| "Could not start adding a passkey.".to_owned())?;
                let credential = register_passkey_ceremony(options).await?;
                finish_passkey_registration(credential)
                    .await
                    .map_err(|_| "The passkey could not be saved.".to_owned())
            }
            .await;
            match result {
                Ok(()) => {
                    banner.set(Some(Ok(
                        "Passkey added. You can sign in with it now.".to_owned()
                    )));
                    refresh.set(refresh().wrapping_add(1));
                }
                Err(message) => banner.set(Some(Err(message))),
            }
            adding.set(false);
        });
    };

    rsx! {
        section { class: "account-card",
            h2 { class: "account-card__title", "Passkeys" }
            p { class: "account-card__lead",
                "Sign in with Face ID or Touch ID instead of your password. "
                "Add one on each phone or computer you use. Every sign-in still "
                "needs the emailed code."
            }

            match &*passkeys.read() {
                None => rsx! { p { class: "loading-text", "Loading passkeys…" } },
                Some(Err(_)) => rsx! {
                    p { class: "account-card__error", role: "alert", "Could not load your passkeys." }
                },
                Some(Ok(list)) if list.is_empty() => rsx! {
                    p { class: "text-muted", "No passkeys yet." }
                },
                Some(Ok(list)) => rsx! {
                    ul { class: "passkey-list",
                        for (i, key) in list.iter().enumerate() {
                            li { key: "{i}",
                                "Passkey {i + 1}: added {key.added_on}"
                                if let Some(used) = &key.last_used_on {
                                    ", last used {used}"
                                } else {
                                    ", not used yet"
                                }
                            }
                        }
                    }
                },
            }

            button {
                class: "pull-btn",
                r#type: "button",
                disabled: adding(),
                onclick: on_add,
                if adding() { "Waiting for your device…" } else { "Add a passkey on this device" }
            }

            match banner() {
                Some(Ok(msg)) => rsx! { p { class: "pull-status pull-status--ok", "{msg}" } },
                Some(Err(msg)) => rsx! { p { class: "pull-status pull-status--err", role: "alert", "{msg}" } },
                None => rsx! {},
            }
        }
    }
}
