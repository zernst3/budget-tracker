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
    AmazonEmailReviewDto, confirm_amazon_email_review, dismiss_amazon_email_review,
    is_valid_confirm_amount_input, list_amazon_email_reviews, list_amazon_emails_waiting,
    waiting_line,
};

/// The review list. Renders nothing when it is empty.
///
/// `refresh` is the page's refresh counter, passed as the signal so the list
/// re-fetches when it changes (see `PrePlaidPending`). `on_changed` fires
/// after a confirmation or dismissal.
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
                    "These forwarded emails could not be added by themselves. For an order, check the total in your mail and confirm it here; otherwise dismiss it."
                }
            }
            if let Some(msg) = error() {
                p { class: "text-error", role: "alert", "{msg}" }
            }
            div { class: "inbox",
                for item in list {
                    AmazonEmailReviewCard {
                        key: "{item.id}",
                        item: item,
                        on_changed: move |()| on_changed.call(()),
                        on_error: move |msg| error.set(msg),
                    }
                }
            }
        }
    }
}

#[component]
fn AmazonEmailReviewCard(
    item: AmazonEmailReviewDto,
    on_changed: EventHandler<()>,
    on_error: EventHandler<Option<String>>,
) -> Element {
    let initial = item.suggested_amount.clone().unwrap_or_default();
    let mut amount_input = use_signal(move || initial);
    let mut busy = use_signal(|| false);
    let valid_amount = is_valid_confirm_amount_input(&amount_input());

    let id_for_confirm = item.id.clone();
    let id_for_dismiss = item.id.clone();

    rsx! {
        div { class: "inbox-card",
            div { class: "inbox-card__header",
                span { class: "inbox-card__date", "{item.received_on}" }
                span { class: "inbox-card__desc", "{item.subject}" }
                if !item.can_confirm {
                    button {
                        r#type: "button",
                        class: "btn--ghost pre-plaid__remove",
                        title: "Dismiss: I have checked this email",
                        disabled: busy(),
                        onclick: move |_| {
                            let id = id_for_dismiss.clone();
                            busy.set(true);
                            spawn(async move {
                                match dismiss_amazon_email_review(id).await {
                                    Ok(()) => {
                                        on_error.call(None);
                                        on_changed.call(());
                                    }
                                    Err(e) => on_error.call(Some(format!("Could not dismiss: {e}"))),
                                }
                                busy.set(false);
                            });
                        },
                        "Dismiss"
                    }
                }
            }
            p { class: "text-muted",
                "{item.kind}"
                if let Some(n) = &item.order_number {
                    " · order {n}"
                }
                " · {item.detail}"
            }
            if item.can_confirm {
                div { class: "amazon-review__actions",
                    label { class: "amazon-review__amount-wrap",
                        span { class: "amazon-review__dollar", "$" }
                        input {
                            r#type: "text",
                            inputmode: "decimal",
                            class: "amazon-review__amount-input",
                            aria_label: "Order total in dollars",
                            placeholder: "0.00",
                            value: "{amount_input}",
                            disabled: busy(),
                            oninput: move |e| amount_input.set(e.value()),
                        }
                    }
                    button {
                        r#type: "button",
                        class: "btn--primary",
                        disabled: busy() || !valid_amount,
                        onclick: move |_| {
                            let id = id_for_confirm.clone();
                            let amt = amount_input();
                            busy.set(true);
                            spawn(async move {
                                match confirm_amazon_email_review(id, amt).await {
                                    Ok(()) => {
                                        on_error.call(None);
                                        on_changed.call(());
                                    }
                                    Err(e) => on_error.call(Some(format!("Could not confirm: {e}"))),
                                }
                                busy.set(false);
                            });
                        },
                        if busy() { "Confirming..." } else { "Confirm" }
                    }
                    button {
                        r#type: "button",
                        class: "btn--ghost",
                        title: "Dismiss: I have checked this email",
                        disabled: busy(),
                        onclick: {
                            let id_dismiss = item.id.clone();
                            move |_| {
                                let id = id_dismiss.clone();
                                busy.set(true);
                                spawn(async move {
                                    match dismiss_amazon_email_review(id).await {
                                        Ok(()) => {
                                            on_error.call(None);
                                            on_changed.call(());
                                        }
                                        Err(e) => on_error.call(Some(format!("Could not dismiss: {e}"))),
                                    }
                                    busy.set(false);
                                });
                            }
                        },
                        "Dismiss"
                    }
                }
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
