//! Annual Actuals & Inflation-Adjusted Budget Planning card (`SPEC §4.6`).
//!
//! Mounted on `/settings` beside `BudgetVersionCard` so Zach can inspect
//! year-end actuals (including backfilled closed historical months), apply an
//! inflation factor, and use the monthly averages to set up a March raise /
//! new-year / mid-year budget version.

use dioxus::prelude::*;

use crate::components::KeyColumnsToggle;
use crate::services::annual_actuals::{AnnualActualsDto, get_annual_actuals};
use crate::views::ledger::fmt_currency;

/// Year-end actuals & inflation-adjusted monthly target card.
#[component]
pub fn AnnualActualsCard() -> Element {
    let mut selected_year = use_signal(|| 2026_i32);
    let mut inflation_input = use_signal(|| "3.0".to_owned());
    let mut applied_inflation = use_signal(|| "3.0".to_owned());

    let report_res: Resource<Result<AnnualActualsDto, ServerFnError>> = use_resource(move || {
        let yr = selected_year();
        let inf = applied_inflation();
        async move { get_annual_actuals(yr, inf).await }
    });

    rsx! {
        section { class: "account-card",
            div { class: "account-card__head",
                h2 { class: "account-card__title", "Year-End Actuals & Inflation Planner" }
            }
            p { class: "account-card__desc",
                "Review settled actuals across the year (including backfilled historical months) and preview inflation-adjusted monthly targets for your March or mid-year budget reset."
            }

            div { class: "income-form", style: "margin-bottom: 1rem; gap: 0.75rem;",
                label { class: "field-label",
                    "Year"
                    select {
                        class: "field-input",
                        value: "{selected_year}",
                        onchange: move |evt| {
                            if let Ok(yr) = evt.value().parse::<i32>() {
                                selected_year.set(yr);
                            }
                        },
                        if let Some(Ok(ref dto)) = *report_res.read() {
                            for yr in &dto.available_years {
                                option { key: "{yr}", value: "{yr}", "{yr}" }
                            }
                        } else {
                            option { value: "2026", "2026" }
                        }
                    }
                }
                label { class: "field-label",
                    "Inflation (%)"
                    input {
                        class: "field-input",
                        r#type: "text",
                        inputmode: "decimal",
                        value: "{inflation_input}",
                        oninput: move |evt| inflation_input.set(evt.value()),
                    }
                }
                button {
                    class: "btn btn--ghost",
                    r#type: "button",
                    onclick: move |_| applied_inflation.set(inflation_input.read().clone()),
                    "Recalculate"
                }
            }

            match &*report_res.read() {
                None => rsx! {
                    p { class: "text-muted", "Loading annual actuals..." }
                },
                Some(Err(e)) => rsx! {
                    p { class: "account-card__error", role: "alert", "Could not load annual actuals: {e}" }
                },
                Some(Ok(dto)) if dto.categories.is_empty() => rsx! {
                    p { class: "text-muted", "No settled expense transactions recorded for {dto.year} yet." }
                },
                Some(Ok(dto)) => rsx! {
                    p { class: "text-muted", style: "margin-bottom: 0.5rem;",
                        "Based on {dto.months_observed} month(s) of settled actuals in {dto.year} ({dto.inflation_pct} inflation)."
                    }
                    KeyColumnsToggle {}
                    div { class: "envelope-table-wrap",
                        table { class: "envelope-table",
                            thead {
                                tr {
                                    th { "Category" }
                                    th { class: "col-opt", "Active Months" }
                                    th { class: "col-opt", "YTD Actual" }
                                    th { "Monthly Avg" }
                                    th { "Target ({dto.inflation_pct})" }
                                }
                            }
                            tbody {
                                for row in &dto.categories {
                                    tr { key: "{row.category_name}",
                                        td { "{row.category_name}" }
                                        td { class: "col-opt", "{row.active_months}" }
                                        td { class: "col-opt", "{fmt_currency(row.ytd_actual)}" }
                                        td { "{fmt_currency(row.monthly_average)}" }
                                        td { "{fmt_currency(row.inflation_adjusted_monthly)}" }
                                    }
                                }
                            }
                            tfoot {
                                tr { class: "envelope-total-row",
                                    td { strong { "Total" } }
                                    td { class: "col-opt", "{dto.months_observed} mo" }
                                    td { class: "col-opt", strong { "{fmt_currency(dto.total_ytd_actual)}" } }
                                    td { strong { "{fmt_currency(dto.total_monthly_average)}" } }
                                    td { strong { "{fmt_currency(dto.total_inflation_adjusted_monthly)}" } }
                                }
                            }
                        }
                    }
                },
            }
        }
    }
}
