//! `/pending` in Ledger Plaid mode: the pending charges entered before the switch
//! to Plaid that no Plaid transaction has taken over yet
//! (`docs/PLAID_SYNC_DESIGN.md` §2.10).
//!
//! Each Sync Plaid hands these to their Plaid transactions when one matches. One
//! still listed about two weeks after its date most likely never posted (a
//! cancelled hold, or a card Plaid does not cover); the user removes it here. The
//! server removes only pre-Plaid pending rows, posting a carryover correction when
//! the month already rolled over.

use dioxus::prelude::*;

use crate::services::{list_pre_plaid_pending_charges, remove_pre_plaid_pending_charge};
use crate::views::ledger::fmt_currency;

/// The pre-Plaid pending list. Renders nothing when the list is empty.
///
/// `refresh` is the page's own refresh counter, passed as the signal itself: the
/// list re-fetches whenever it changes (a sync, a triage, a removal here). A plain
/// `u32` prop would be captured once by `use_resource` and never re-read, which
/// left adopted rows on screen after Sync Plaid (seen in the Sandbox run).
/// `on_changed` fires after a removal; the page bumps `refresh` there.
#[component]
pub fn PrePlaidPending(refresh: Signal<u32>, on_changed: EventHandler<()>) -> Element {
    let mut error = use_signal(|| None::<String>);
    let rows = use_resource(move || {
        let _ = refresh();
        async move { list_pre_plaid_pending_charges().await }
    });

    let list = match &*rows.read() {
        Some(Ok(list)) if !list.is_empty() => list.clone(),
        Some(Err(e)) => {
            return rsx! {
                p { class: "text-error", role: "alert", "Could not load pre-Plaid pending charges: {e}" }
            };
        }
        _ => return rsx! {},
    };

    rsx! {
        section { class: "pre-plaid", aria_label: "Pending charges from before the switch to Plaid",
            h2 { class: "pre-plaid__title", "Pending charges from before the switch to Plaid" }
            p { class: "text-muted",
                "Each Sync Plaid matches these to their Plaid transactions and closes them, counted once with your category kept. One still here about two weeks after its date most likely never posted (a cancelled hold, or a card Plaid does not cover): remove it."
            }
            if let Some(msg) = error() {
                p { class: "text-error", role: "alert", "{msg}" }
            }
            div { class: "inbox",
                for charge in list {
                    div { class: "inbox-card", key: "{charge.id}",
                        div { class: "inbox-card__header",
                            span { class: "inbox-card__date", "{charge.date}" }
                            span { class: "inbox-card__amount", "{fmt_currency(charge.amount)}" }
                            span { class: "inbox-card__desc", "{charge.description}" }
                            button {
                                r#type: "button",
                                class: "btn--ghost pre-plaid__remove",
                                title: "Remove this charge: it never posted",
                                onclick: {
                                    let id = charge.id.clone();
                                    move |_| {
                                        let id = id.clone();
                                        spawn(async move {
                                            match remove_pre_plaid_pending_charge(id).await {
                                                Ok(()) => {
                                                    error.set(None);
                                                    on_changed.call(());
                                                }
                                                Err(e) => error.set(Some(format!("Could not remove: {e}"))),
                                            }
                                        });
                                    }
                                },
                                "Remove"
                            }
                        }
                    }
                }
            }
        }
    }
}
