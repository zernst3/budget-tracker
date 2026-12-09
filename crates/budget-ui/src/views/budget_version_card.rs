//! Budget version switcher + "Start new budget version" card (e.g. yearly
//! March budget transitions) composed inside `BudgetSettingsPanel`.

use chrono::Datelike;
use dioxus::prelude::*;

use crate::services::{BudgetVersionSummaryDto, StartNewBudgetRequest, start_new_budget_version};

/// Card letting the user inspect/switch budget versions and create a new
/// future-effective budget version (cloning all active categories).
#[component]
#[must_use]
pub fn BudgetVersionCard(
    selected_budget_id: String,
    versions: Vec<BudgetVersionSummaryDto>,
    on_select_version: EventHandler<String>,
    on_created: EventHandler<String>,
) -> Element {
    let (default_year, default_month, default_name) = default_next_march_plan();
    let mut name_input = use_signal(move || default_name);
    let mut month_input = use_signal(move || format!("{default_year:04}-{default_month:02}"));
    let mut creating = use_signal(|| false);
    let mut status: Signal<Option<Result<String, String>>> = use_signal(|| None);

    let on_create = move |_| {
        if creating() {
            return;
        }
        let name = name_input().trim().to_owned();
        if name.is_empty() {
            status.set(Some(Err(
                "Enter a budget name (e.g. 2027 Budget).".to_owned()
            )));
            return;
        }
        let Some((year, month)) = parse_year_month(&month_input()) else {
            status.set(Some(Err(
                "Enter an effective month as YYYY-MM (e.g. 2027-03).".to_owned(),
            )));
            return;
        };

        creating.set(true);
        status.set(None);
        spawn(async move {
            match start_new_budget_version(StartNewBudgetRequest {
                name,
                effective_year: year,
                effective_month: month,
            })
            .await
            {
                Ok(dto) => {
                    let msg = format!(
                        "Created '{}' effective {} ({} categories cloned).",
                        dto.budget_name,
                        dto.effective_from,
                        dto.categories.len()
                    );
                    status.set(Some(Ok(msg)));
                    on_created.call(dto.budget_id);
                }
                Err(e) => status.set(Some(Err(format!("Could not create budget: {e}")))),
            }
            creating.set(false);
        });
    };

    rsx! {
        section { class: "account-card account-card--wide",
            h2 { class: "account-card__title", "Budget versions (yearly budget)" }
            p { class: "account-card__lead",
                "Past months stay frozen on their budget version. Starting a new budget version "
                "(e.g. every March) clones your active categories into a new version effective the "
                "1st of that month, omits retired categories, and carries your rolling Other balance forward automatically."
            }

            if !versions.is_empty() {
                div { class: "settings-income-row", style: "margin-bottom: 1rem;",
                    label { class: "field-label",
                        "Viewing / editing version"
                        select {
                            class: "settings-version-select",
                            value: "{selected_budget_id}",
                            onchange: move |e| on_select_version.call(e.value()),
                            for ver in versions.iter() {
                                option {
                                    key: "{ver.id}",
                                    value: "{ver.id}",
                                    "{format_version_label(ver)}"
                                }
                            }
                        }
                    }
                }
            }

            div { class: "settings-income-row",
                label { class: "field-label",
                    "New budget name"
                    input {
                        class: "settings-money-input",
                        style: "width: 210px;",
                        r#type: "text",
                        placeholder: "e.g. 2027 Budget",
                        value: "{name_input}",
                        disabled: creating(),
                        oninput: move |e| {
                            name_input.set(e.value());
                            status.set(None);
                        },
                    }
                }
                label { class: "field-label",
                    "Effective month (starts on the 1st)"
                    input {
                        class: "settings-money-input",
                        r#type: "month",
                        value: "{month_input}",
                        disabled: creating(),
                        oninput: move |e| {
                            month_input.set(e.value());
                            status.set(None);
                        },
                    }
                }
                button {
                    class: "pull-btn",
                    r#type: "button",
                    disabled: creating() || versions.is_empty(),
                    onclick: on_create,
                    if creating() { "Creating…" } else { "Start new budget" }
                }
            }

            if let Some(res) = &*status.read() {
                match res {
                    Ok(msg) => rsx! { p { class: "pull-status pull-status--ok", "{msg}" } },
                    Err(msg) => rsx! { p { class: "pull-status pull-status--err", role: "alert", "{msg}" } },
                }
            }
        }
    }
}

fn format_version_label(ver: &BudgetVersionSummaryDto) -> String {
    match &ver.effective_to {
        Some(to) => format!("{} ({} to {})", ver.name, ver.effective_from, to),
        None => format!("{} (from {}, current)", ver.name, ver.effective_from),
    }
}

fn default_next_march_plan() -> (i32, u32, String) {
    let now = chrono::Utc::now().date_naive();
    let target_year = if now.month() < 3 {
        now.year()
    } else {
        now.year() + 1
    };
    (target_year, 3, format!("{target_year} Budget"))
}

fn parse_year_month(raw: &str) -> Option<(i32, u32)> {
    let trimmed = raw.trim();
    let (y_str, m_str) = trimmed.split_once('-')?;
    let year = y_str.parse::<i32>().ok()?;
    let month = m_str.parse::<u32>().ok()?;
    if (2020..=2100).contains(&year) && (1..=12).contains(&month) {
        Some((year, month))
    } else {
        None
    }
}
