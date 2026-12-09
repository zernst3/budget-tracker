//! Modal dialog for pasting raw Bank of America / Synchrony pending tables or
//! order emails directly into the `/pending` Triage Inbox.

use dioxus::prelude::*;
use std::fmt::Write as _;

use crate::services::{PastePendingResultDto, import_pasted_pending};

/// Format the completion banner after importing pasted pending transactions.
#[must_use]
pub fn format_paste_pending_summary(res: &PastePendingResultDto) -> String {
    if let Some(note) = &res.note {
        return format!("{note} (model: {})", res.model_used);
    }
    let mut msg = format!(
        "Imported {} pending transaction(s) into Triage Inbox (model: {})",
        res.imported, res.model_used
    );
    if res.skipped_duplicates > 0 {
        let _ = write!(
            msg,
            "; {} already-pending duplicate(s) skipped",
            res.skipped_duplicates
        );
    }
    msg.push('.');
    msg
}

/// Modal dialog letting Zach paste Bank of America / Synchrony pending tables
/// or Amazon order emails straight into the `/pending` triage queue.
#[component]
pub fn PastePendingDialog(
    open: bool,
    on_close: EventHandler<()>,
    on_imported: EventHandler<PastePendingResultDto>,
) -> Element {
    let mut raw_text = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let mut error_msg = use_signal(|| Option::<String>::None);

    if !open {
        return rsx! {};
    }

    let on_submit = move |evt: FormEvent| {
        evt.prevent_default();
        if *submitting.read() {
            return;
        }
        let text = raw_text.read().clone();
        if text.trim().is_empty() {
            error_msg.set(Some(
                "Paste at least one pending transaction first.".to_owned(),
            ));
            return;
        }
        submitting.set(true);
        error_msg.set(None);
        spawn(async move {
            match import_pasted_pending(text).await {
                Ok(res) => {
                    submitting.set(false);
                    raw_text.set(String::new());
                    on_imported.call(res);
                }
                Err(e) => {
                    submitting.set(false);
                    error_msg.set(Some(format!("Could not extract pending items: {e}")));
                }
            }
        });
    };

    rsx! {
        div {
            class: "modal-backdrop",
            tabindex: "-1",
            onkeydown: move |evt| {
                if evt.key() == Key::Escape && !*submitting.read() {
                    on_close.call(());
                }
            },
            onclick: move |_| {
                if !*submitting.read() {
                    on_close.call(());
                }
            },
            div {
                class: "modal-dialog",
                role: "dialog",
                aria_modal: "true",
                aria_labelledby: "paste-pending-dialog-title",
                tabindex: "-1",
                onmounted: move |evt| {
                    spawn(async move {
                        let _ = evt.set_focus(true).await;
                    });
                },
                onclick: move |evt| evt.stop_propagation(),

                div { class: "modal-dialog__header",
                    h2 { id: "paste-pending-dialog-title", class: "modal-dialog__title",
                        "Paste Pending Transactions"
                    }
                    button {
                        r#type: "button",
                        class: "btn--ghost",
                        disabled: *submitting.read(),
                        onclick: move |_| on_close.call(()),
                        "Close"
                    }
                }

                form { onsubmit: on_submit,
                    div { class: "modal-dialog__body",
                        p { class: "text-muted", style: "margin: 0 0 0.75rem;",
                            "Paste your Bank of America / Synchrony Pending table directly from your browser (or an Amazon order email). Extracted items land in the Pending Triage inbox below so you can Auto-Fill and triage them just like closed CSV transactions."
                        }
                        textarea {
                            class: "assistant-input",
                            style: "width: 100%; box-sizing: border-box;",
                            rows: 8,
                            placeholder: "Paste Bank of America / Synchrony pending rows or an order confirmation email...",
                            value: "{raw_text}",
                            disabled: *submitting.read(),
                            oninput: move |evt| raw_text.set(evt.value()),
                        }
                        if let Some(err) = error_msg.read().as_ref() {
                            p { class: "text-error", role: "alert", style: "margin-top: 0.5rem;", "{err}" }
                        }
                    }
                    div { class: "modal-dialog__footer",
                        button {
                            r#type: "button",
                            class: "btn--ghost",
                            disabled: *submitting.read(),
                            onclick: move |_| on_close.call(()),
                            "Cancel"
                        }
                        button {
                            r#type: "submit",
                            class: "pull-btn",
                            disabled: *submitting.read(),
                            if *submitting.read() { "Extracting…" } else { "Extract to Triage Inbox" }
                        }
                    }
                }
            }
        }
    }
}
