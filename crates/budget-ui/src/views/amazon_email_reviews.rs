//! `/pending`: forwarded Amazon emails the app could not apply by itself
//! (`docs/AMAZON_EMAIL_INGEST.md`), such as an order email with no total or a
//! shipment for an order it never saw. Each says why; the user checks the
//! email, adds the charge by hand if needed, then dismisses it here.
//!
//! The same area also shows one read-only line while emails are saved but not
//! read yet (the AI is busy or retrying), so an email that has arrived is never
//! invisible.
//!
//! Emails that were applied do not show here: their rows wait in the triage
//! inbox below, uncategorized, like every other new transaction.

use dioxus::prelude::*;

use crate::services::amazon_emails::{
    dismiss_amazon_email_review, list_amazon_email_reviews, list_amazon_emails_waiting,
    waiting_line,
};

/// The review list. Renders nothing when it is empty.
///
/// `refresh` is the page's refresh counter, passed as the signal so the list
/// re-fetches when it changes (see `PrePlaidPending`). `on_changed` fires
/// after a dismissal.
#[component]
pub fn AmazonEmailReviews(refresh: Signal<u32>, on_changed: EventHandler<()>) -> Element {
    let mut error = use_signal(|| None::<String>);
    let rows = use_resource(move || {
        let _ = refresh();
        async move { list_amazon_email_reviews().await }
    });

    // Loaded with the page (and when `refresh` changes), never on a timer.
    let waiting = use_resource(move || {
        let _ = refresh();
        async move { list_amazon_emails_waiting().await }
    });

    let list = match &*rows.read() {
        Some(Ok(list)) => list.clone(),
        Some(Err(e)) => {
            return rsx! {
                p { class: "text-error", role: "alert", "Could not load Amazon emails to review: {e}" }
            };
        }
        None => Vec::new(),
    };
    // A failed lookup of unread emails only hides the line; the review list
    // above is what needs the owner.
    let waiting_text = match &*waiting.read() {
        Some(Ok(items)) => waiting_line(items),
        _ => None,
    };
    if list.is_empty() && waiting_text.is_none() {
        return rsx! {};
    }

    rsx! {
        section { class: "pre-plaid", aria_label: "Amazon emails to review",
            h2 { class: "pre-plaid__title", "Amazon emails to review" }
            if let Some(text) = &waiting_text {
                p { class: "text-muted", role: "status", "{text}" }
            }
            if !list.is_empty() {
                p { class: "text-muted",
                    "These forwarded emails could not be added by themselves. Check each in your mail, add the charge by hand if one is missing, then dismiss it."
                }
            }
            if let Some(msg) = error() {
                p { class: "text-error", role: "alert", "{msg}" }
            }
            div { class: "inbox",
                for item in list {
                    div { class: "inbox-card", key: "{item.id}",
                        div { class: "inbox-card__header",
                            span { class: "inbox-card__date", "{item.received_on}" }
                            span { class: "inbox-card__desc", "{item.subject}" }
                            button {
                                r#type: "button",
                                class: "btn--ghost pre-plaid__remove",
                                title: "Dismiss: I have checked this email",
                                onclick: {
                                    let id = item.id.clone();
                                    move |_| {
                                        let id = id.clone();
                                        spawn(async move {
                                            match dismiss_amazon_email_review(id).await {
                                                Ok(()) => {
                                                    error.set(None);
                                                    on_changed.call(());
                                                }
                                                Err(e) => error.set(Some(format!("Could not dismiss: {e}"))),
                                            }
                                        });
                                    }
                                },
                                "Dismiss"
                            }
                        }
                        p { class: "text-muted",
                            "{item.kind}"
                            if let Some(n) = &item.order_number {
                                " · order {n}"
                            }
                            " · {item.detail}"
                        }
                        if let Some(link) = &item.link {
                            p {
                                a {
                                    href: "{link}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    "Confirm forwarding in Gmail"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
