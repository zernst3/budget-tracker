//! The "Models" box in the AI review panel (backlog item 29): each tier's
//! Gemini model, a warning when Google stopped listing one, and the other text
//! models on offer with one-click "Use as Pro / Flash / Lite".

use dioxus::prelude::*;

use crate::services::model_tiers::{ModelCheckDto, model_check, set_model_tier};

/// The model check. `on_changed` fires after a pick is saved so the model
/// dropdown reloads.
#[component]
pub fn ModelTiersPanel(on_changed: EventHandler<()>) -> Element {
    let mut force = use_signal(|| false);
    let mut check = use_resource(move || async move { model_check(*force.peek()).await });
    let mut saving = use_signal(|| false);
    let mut message = use_signal(|| None::<Result<String, String>>);

    let tiers_needing_attention = match &*check.read() {
        Some(Ok(dto)) => dto.tiers.iter().filter(|t| t.listed == Some(false)).count(),
        _ => 0,
    };

    let mut pick = move |tier: String, label: String, model_id: String| {
        if *saving.read() {
            return;
        }
        saving.set(true);
        message.set(None);
        spawn(async move {
            match set_model_tier(tier, model_id.clone()).await {
                Ok(_) => {
                    message.set(Some(Ok(format!("{label} now uses {model_id}."))));
                    check.restart();
                    on_changed.call(());
                }
                Err(e) => message.set(Some(Err(match e {
                    ServerFnError::ServerError { message, .. } => message,
                    other => other.to_string(),
                }))),
            }
            saving.set(false);
        });
    };

    rsx! {
        // Open when a tier needs a pick, and stays open after one so its
        // confirmation (or error) stays in view.
        details { class: "model-tiers", open: tiers_needing_attention > 0 || message.read().is_some(),
            summary {
                "Models"
                if tiers_needing_attention > 0 {
                    span { class: "model-tiers-alert", " — {tiers_needing_attention} need a new pick" }
                }
            }
            {match &*check.read() {
                None => rsx! { p { class: "loading-text", "Checking Google's model list…" } },
                Some(Err(_)) => rsx! { p { class: "error-text", "The model check could not load." } },
                Some(Ok(dto)) => {
                    let dto: ModelCheckDto = dto.clone();
                    rsx! {
                        ul { class: "model-tier-list",
                            for t in dto.tiers.clone() {
                                li { key: "{t.tier}", class: "model-tier-row",
                                    span { class: "model-tier-label", "{t.label}" }
                                    span { class: "model-tier-id", "{t.model_id}" }
                                    span { class: "model-tier-source",
                                        if t.picked { "picked here" } else { "from config" }
                                    }
                                    if t.listed == Some(false) {
                                        span { class: "model-tier-gone",
                                            "Google no longer lists this model: pick a replacement below." }
                                    }
                                }
                            }
                        }
                        if let Some(note) = &dto.note {
                            p { class: "muted-text", "{note}" }
                        }
                        if !dto.offered.is_empty() {
                            p { class: "model-offered-heading",
                                "Other text models Google offers ({dto.offered.len()}). Google's list does \
                                 not say which tier a model is, so you choose:" }
                            ul { class: "model-offered-list",
                                for m in dto.offered.clone() {
                                    li { key: "{m.id}", class: "model-offered-row",
                                        span { class: "model-offered-id",
                                            "{m.id}"
                                            if m.preview { span { class: "model-preview-tag", " preview" } }
                                        }
                                        span { class: "model-offered-name", "{m.display_name}" }
                                        span { class: "model-offered-actions",
                                            for t in dto.tiers.clone() {
                                                button {
                                                    key: "{t.tier}",
                                                    class: "model-use-button",
                                                    disabled: *saving.read(),
                                                    onclick: {
                                                        let id = m.id.clone();
                                                        let tier = t.tier.clone();
                                                        let label = t.label.clone();
                                                        move |_| pick(tier.clone(), label.clone(), id.clone())
                                                    },
                                                    "Use as {t.label}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        p { class: "muted-text model-checked",
                            if let Some(at) = &dto.checked_at { "Google's list checked {at}. " }
                            button {
                                class: "model-check-now",
                                disabled: *saving.read(),
                                onclick: move |_| {
                                    force.set(true);
                                    check.restart();
                                },
                                "Check now"
                            }
                        }
                    }
                }
            }}
            {match &*message.read() {
                Some(Ok(m)) => rsx! { p { class: "status-text", "{m}" } },
                Some(Err(m)) => rsx! { p { class: "error-text", "{m}" } },
                None => rsx! {},
            }}
        }
    }
}
