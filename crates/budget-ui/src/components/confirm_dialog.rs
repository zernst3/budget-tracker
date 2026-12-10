//! `ConfirmDialog` — the canonical "are you sure?" dialog primitive
//! (`RUST-DIOXUS-14`).
//!
//! It reuses the app's existing dialog styling (`.modal-backdrop`,
//! `.modal-dialog` and its `__header` / `__body` / `__footer` parts), which
//! `xp.css` turns into an XP window with a blue title bar and a red close
//! square, and `mobile.css` docks to the bottom of a phone screen.
//!
//! ## Behavior
//!
//! - Only the confirm button fires `on_confirm`.
//! - Cancel, the title-bar close square, Escape, and a click or tap on the
//!   backdrop outside the dialog all fire `on_cancel`.
//! - While `busy` is true every button is disabled and nothing cancels, so a
//!   save in flight cannot be abandoned half-way.
//! - On open, focus moves to the Cancel button: Enter or Space on a dialog
//!   that appeared by accident does nothing harmful, and Escape works at once.
//!
//! The parent decides whether the dialog is open by rendering it or not.

use dioxus::prelude::*;

/// A modal confirm / cancel dialog.
///
/// ### Props
///
/// - `id` — a DOM id prefix, unique on the page (the title's id is derived
///   from it for `aria-labelledby`).
/// - `title` — the title-bar text.
/// - `confirm_label` / `cancel_label` — the two button labels.
/// - `busy` — disables every button and blocks cancelling while true.
/// - `on_confirm` / `on_cancel` — see the module docs.
/// - `children` — the dialog body.
#[component]
#[must_use]
pub fn ConfirmDialog(
    id: String,
    title: String,
    confirm_label: String,
    #[props(default = "Cancel".to_owned())] cancel_label: String,
    #[props(default)] busy: bool,
    on_confirm: EventHandler<()>,
    on_cancel: EventHandler<()>,
    children: Element,
) -> Element {
    let title_id = format!("{id}-title");

    rsx! {
        div {
            class: "modal-backdrop confirm-dialog-backdrop",
            onkeydown: move |evt: KeyboardEvent| {
                if evt.key() == Key::Escape && !busy {
                    evt.stop_propagation();
                    on_cancel.call(());
                }
            },
            // A click or tap outside the dialog cancels (the dialog itself stops
            // propagation below, so only true outside clicks reach here).
            onclick: move |_| {
                if !busy {
                    on_cancel.call(());
                }
            },
            div {
                id: "{id}",
                class: "modal-dialog confirm-dialog",
                role: "alertdialog",
                aria_modal: "true",
                aria_labelledby: "{title_id}",
                onclick: move |evt| evt.stop_propagation(),

                div { class: "modal-dialog__header",
                    h2 { id: "{title_id}", class: "modal-dialog__title", "{title}" }
                    button {
                        r#type: "button",
                        class: "modal-dialog__close",
                        aria_label: "Close without changing anything",
                        disabled: busy,
                        onclick: move |_| on_cancel.call(()),
                        "×"
                    }
                }

                div { class: "modal-dialog__body confirm-dialog__body", {children} }

                div { class: "modal-dialog__footer",
                    button {
                        r#type: "button",
                        class: "btn btn--ghost confirm-dialog__cancel",
                        disabled: busy,
                        onmounted: move |evt| {
                            spawn(async move {
                                let _ = evt.set_focus(true).await;
                            });
                        },
                        onclick: move |_| on_cancel.call(()),
                        "{cancel_label}"
                    }
                    button {
                        r#type: "button",
                        class: "btn btn--primary confirm-dialog__confirm",
                        disabled: busy,
                        onclick: move |_| on_confirm.call(()),
                        "{confirm_label}"
                    }
                }
            }
        }
    }
}
