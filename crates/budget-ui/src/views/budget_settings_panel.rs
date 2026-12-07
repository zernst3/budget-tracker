//! Budget & Income Settings panel (Expected Monthly Income + per-category
//! monthly budget & "Assumed expense" toggle).
//!
//! Lives in `views/` per `RUST-DIOXUS-1` (invokes server functions directly)
//! and is composed onto [`crate::views::AccountView`] (`/account`).

use std::collections::HashMap;
use std::str::FromStr;

use budget_domain::Money;
use dioxus::prelude::*;
use rust_decimal::Decimal;

use crate::services::{
    AddCategoryRequest, BudgetCategorySettingDto, UpdateCategorySettingRequest, add_category,
    get_budget_settings, restore_category, retire_category, save_category_setting,
    save_monthly_income,
};
use crate::views::BudgetVersionCard;
use crate::views::ledger::fmt_currency;

#[derive(Clone, Default)]
struct CategoryDraft {
    amount_str: String,
    is_assumed_expense: bool,
    expected_bills_str: String,
    saving: bool,
    status: Option<Result<String, String>>,
}

/// Editable Expected Monthly Income + Budget Categories settings panel.
#[component]
#[must_use]
pub fn BudgetSettingsPanel() -> Element {
    let mut refresh = use_signal(|| 0_u32);
    let mut selected_budget_id: Signal<Option<String>> = use_signal(|| None);
    let settings = use_resource(move || {
        let _ = refresh();
        let target_id = selected_budget_id();
        async move { get_budget_settings(target_id).await }
    });

    match &*settings.read() {
        None => rsx! {
            section { class: "account-card",
                p { class: "loading-text", "Loading budget & income settings…" }
            }
        },
        Some(Err(e)) => rsx! {
            section { class: "account-card",
                p { class: "account-card__error", role: "alert",
                    "Could not load budget settings: {e}"
                }
            }
        },
        Some(Ok(data)) => {
            let data = data.clone();
            rsx! {
                IncomeSettingsCard {
                    initial_monthly: data.income.monthly_income,
                    configured: data.income.configured,
                    on_saved: move |()| refresh.set(refresh().wrapping_add(1)),
                }
                BudgetVersionCard {
                    selected_budget_id: data.budget_id.clone(),
                    versions: data.versions.clone(),
                    on_select_version: move |id: String| {
                        selected_budget_id.set(Some(id));
                    },
                    on_created: move |new_id: String| {
                        selected_budget_id.set(Some(new_id));
                        refresh.set(refresh().wrapping_add(1));
                    },
                }
                crate::views::AnnualActualsCard {}
                CategoriesSettingsCard {
                    budget_id: data.budget_id,
                    budget_name: data.budget_name,
                    categories: data.categories,
                    on_saved: move |()| refresh.set(refresh().wrapping_add(1)),
                }
            }
        }
    }
}

#[component]
fn IncomeSettingsCard(
    initial_monthly: Money,
    configured: bool,
    on_saved: EventHandler<()>,
) -> Element {
    let mut input_val = use_signal(move || {
        if configured {
            format!("{:.2}", initial_monthly.as_decimal())
        } else {
            String::new()
        }
    });
    let mut saving = use_signal(|| false);
    let mut status = use_signal(|| Option::<Result<String, String>>::None);

    let preview_note = match parse_money_input(&input_val.read()) {
        Ok(m) if m.is_positive() => {
            let half = (m.as_decimal() / Decimal::from(2)).round_dp(2);
            if half * Decimal::from(2) == m.as_decimal() {
                Some((
                    true,
                    format!(
                        "2 paychecks/mo × {}",
                        fmt_currency(Money::from_decimal(half))
                    ),
                ))
            } else {
                Some((
                    true,
                    format!(
                        "Exact monthly net pay {} (unequal semimonthly paychecks supported)",
                        fmt_currency(m)
                    ),
                ))
            }
        }
        _ => None,
    };

    let on_submit = move |evt: FormEvent| {
        evt.prevent_default();
        if *saving.read() {
            return;
        }
        let raw = input_val.read().clone();
        let parsed = if raw.trim().is_empty() {
            Ok(Money::ZERO)
        } else {
            parse_money_input(&raw)
        };
        let amount = match parsed {
            Ok(m) => m,
            Err(msg) => {
                status.set(Some(Err(msg)));
                return;
            }
        };

        saving.set(true);
        status.set(Some(Ok("Saving expected income…".to_owned())));
        spawn(async move {
            match save_monthly_income(amount).await {
                Ok(res) => {
                    if res.configured {
                        input_val.set(format!("{:.2}", res.monthly_income.as_decimal()));
                        status.set(Some(Ok(format!(
                            "Saved: {} / month (2 × {} semimonthly paychecks).",
                            fmt_currency(res.monthly_income),
                            fmt_currency(res.per_paycheck)
                        ))));
                    } else {
                        input_val.set(String::new());
                        status.set(Some(Ok(
                            "Cleared fixed income expectation (tracking actuals only).".to_owned(),
                        )));
                    }
                    on_saved.call(());
                }
                Err(e) => status.set(Some(Err(format!("Save failed: {e}")))),
            }
            saving.set(false);
        });
    };

    rsx! {
        section { class: "account-card",
            h2 { class: "account-card__title", "Expected monthly income" }
            p { class: "account-card__lead",
                "Enter your expected monthly take-home pay (split evenly across 2 semimonthly "
                "paychecks). At month-end rollover, your paychecks reconcile against this "
                "figure so regular paychecks are never double-counted as unexpected income."
            }
            form { class: "settings-income-row", onsubmit: on_submit,
                label { class: "field-label",
                    "Monthly income ($)"
                    input {
                        class: "settings-money-input",
                        r#type: "text",
                        inputmode: "decimal",
                        value: "{input_val}",
                        disabled: *saving.read(),
                        oninput: move |e| input_val.set(e.value()),
                        placeholder: "e.g. 6000.00",
                    }
                }
                button {
                    class: "pull-btn",
                    r#type: "submit",
                    disabled: *saving.read(),
                    if *saving.read() { "Saving…" } else { "Save income" }
                }
                if let Some((ok, text)) = preview_note {
                    span {
                        class: if ok { "pull-status" } else { "pull-status pull-status--err" },
                        "{text}"
                    }
                }
            }
            SettingsStatus { status: status.read().clone() }
        }
    }
}

#[component]
fn CategoriesSettingsCard(
    budget_id: String,
    budget_name: String,
    categories: Vec<BudgetCategorySettingDto>,
    on_saved: EventHandler<()>,
) -> Element {
    let drafts = use_signal(HashMap::<String, CategoryDraft>::new);

    rsx! {
        section { class: "account-card account-card--wide",
            h2 { class: "account-card__title",
                if budget_name.is_empty() {
                    "Budget categories"
                } else {
                    "Budget categories — {budget_name}"
                }
            }
            p { class: "account-card__lead",
                "Set each category's monthly budget and choose whether it uses the "
                "\"Assumed expense\" placeholder structure (counts as budgeted intra-month; "
                "exact surplus or deficit reconciles automatically at month-end rollover). "
                "Retiring a category is a soft delete that keeps this month's expenses intact and takes effect next month."
            }
            if categories.is_empty() {
                p { class: "text-muted", "No active budget categories found yet." }
            } else {
                div { class: "envelope-table-wrap",
                    table { class: "envelope-table settings-cat-table",
                        thead {
                            tr {
                                th { "Category" }
                                th { "Monthly budget ($)" }
                                th { "Assumed expense" }
                                th { "Expected bills" }
                                th { "Action" }
                            }
                        }
                        tbody {
                            for cat in categories.iter() {
                                CategorySettingRow {
                                    key: "{cat.id}",
                                    cat: cat.clone(),
                                    drafts,
                                    on_saved,
                                }
                            }
                        }
                    }
                }
            }

            if !budget_id.is_empty() {
                AddCategoryForm { budget_id, on_saved }
            }
        }
    }
}

#[component]
fn CategorySettingRow(
    cat: BudgetCategorySettingDto,
    drafts: Signal<HashMap<String, CategoryDraft>>,
    on_saved: EventHandler<()>,
) -> Element {
    let cat_id = cat.id.clone();
    let default_draft = default_category_draft(&cat);
    let draft = drafts
        .read()
        .get(&cat_id)
        .cloned()
        .unwrap_or_else(|| default_draft.clone());

    let mut drafts_w = drafts;
    let id_amt = cat_id.clone();
    let def_amt = default_draft.clone();
    let on_amount = move |e: FormEvent| {
        let mut map = drafts_w.write();
        let entry = map.entry(id_amt.clone()).or_insert_with(|| def_amt.clone());
        entry.amount_str = e.value();
        entry.status = None;
    };

    let id_flag = cat_id.clone();
    let def_flag = default_draft.clone();
    let on_assumed = move |e: FormEvent| {
        let mut map = drafts_w.write();
        let entry = map
            .entry(id_flag.clone())
            .or_insert_with(|| def_flag.clone());
        entry.is_assumed_expense = e.checked();
        entry.status = None;
    };

    let id_bills = cat_id.clone();
    let def_bills = default_draft.clone();
    let on_bills = move |e: FormEvent| {
        let mut map = drafts_w.write();
        let entry = map
            .entry(id_bills.clone())
            .or_insert_with(|| def_bills.clone());
        entry.expected_bills_str = e.value();
        entry.status = None;
    };

    let id_save = cat_id.clone();
    let def_save = default_draft.clone();
    let on_save = move |_| {
        let id = id_save.clone();
        let fallback = def_save.clone();
        spawn(async move {
            run_category_save(id, fallback, drafts_w, on_saved).await;
        });
    };

    let is_retired = cat.effective_until.is_some();
    let id_retire = cat_id;
    let def_retire = default_draft;
    let on_toggle_retire = move |_| {
        let id = id_retire.clone();
        let fallback = def_retire.clone();
        let restore = is_retired;
        spawn(async move {
            run_category_retire_or_restore(id, restore, fallback, drafts_w, on_saved).await;
        });
    };

    rsx! {
        tr { class: if is_retired { "settings-row--retired" } else { "" },
            td {
                "{cat.name}"
                if cat.is_rollover {
                    span { class: "settings-badge", "Rollover" }
                }
                if let Some(until) = &cat.effective_until {
                    span { class: "settings-badge settings-badge--warn", "Retires after {until}" }
                }
            }
            td {
                input {
                    class: "settings-money-input settings-money-input--sm",
                    r#type: "text",
                    inputmode: "decimal",
                    value: "{draft.amount_str}",
                    disabled: draft.saving,
                    oninput: on_amount,
                }
            }
            td { style: "text-align: center;",
                if cat.is_rollover {
                    span { class: "text-muted", "—" }
                } else {
                    input {
                        r#type: "checkbox",
                        checked: draft.is_assumed_expense,
                        disabled: draft.saving,
                        onchange: on_assumed,
                    }
                }
            }
            td {
                if draft.is_assumed_expense && !cat.is_rollover {
                    input {
                        class: "settings-bills-input",
                        r#type: "number",
                        min: "1",
                        max: "31",
                        placeholder: "1",
                        value: "{draft.expected_bills_str}",
                        disabled: draft.saving,
                        oninput: on_bills,
                    }
                } else {
                    span { class: "text-muted", "—" }
                }
            }
            td {
                div { class: "settings-row-actions",
                    button {
                        class: "triage-btn",
                        r#type: "button",
                        disabled: draft.saving,
                        onclick: on_save,
                        if draft.saving { "…" } else { "Save" }
                    }
                    if !cat.is_rollover {
                        button {
                            class: "btn--ghost btn--sm",
                            r#type: "button",
                            disabled: draft.saving,
                            onclick: on_toggle_retire,
                            if is_retired { "Restore" } else { "Retire next mo." }
                        }
                    }
                    if let Some(res) = &draft.status {
                        match res {
                            Ok(msg) => rsx! { span { class: "pull-status pull-status--ok", "{msg}" } },
                            Err(msg) => rsx! { span { class: "pull-status pull-status--err", "{msg}" } },
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn AddCategoryForm(budget_id: String, on_saved: EventHandler<()>) -> Element {
    let mut name = use_signal(String::new);
    let mut amount_str = use_signal(|| "0.00".to_owned());
    let mut is_assumed = use_signal(|| false);
    let mut one_month_only = use_signal(|| false);
    let mut bills_str = use_signal(String::new);
    let mut adding = use_signal(|| false);
    let mut status: Signal<Option<Result<String, String>>> = use_signal(|| None);

    let on_add = move |_| {
        if adding() {
            return;
        }
        let trimmed_name = name().trim().to_owned();
        if trimmed_name.is_empty() {
            status.set(Some(Err("Enter a category name.".to_owned())));
            return;
        }
        let amount = match parse_money_input(&amount_str()) {
            Ok(m) => m,
            Err(msg) => {
                status.set(Some(Err(msg)));
                return;
            }
        };
        let expected_bills = if is_assumed() && !bills_str().trim().is_empty() {
            match bills_str().trim().parse::<i32>() {
                Ok(n) if (1..=31).contains(&n) => Some(n),
                _ => {
                    status.set(Some(Err("Expected bills must be 1–31.".to_owned())));
                    return;
                }
            }
        } else {
            None
        };

        let target_budget = budget_id.clone();
        adding.set(true);
        status.set(None);
        spawn(async move {
            match add_category(AddCategoryRequest {
                budget_id: Some(target_budget),
                name: trimmed_name,
                amount,
                is_assumed_expense: is_assumed(),
                expected_bills,
                one_month_only: one_month_only(),
            })
            .await
            {
                Ok(created) => {
                    let scope_note = if one_month_only() {
                        " (this month only — auto-retires at month-end)"
                    } else {
                        " (permanent)"
                    };
                    name.set(String::new());
                    amount_str.set("0.00".to_owned());
                    is_assumed.set(false);
                    one_month_only.set(false);
                    bills_str.set(String::new());
                    status.set(Some(Ok(format!("Added '{}'{scope_note}.", created.name))));
                    on_saved.call(());
                }
                Err(e) => status.set(Some(Err(format!("Could not add category: {e}")))),
            }
            adding.set(false);
        });
    };

    rsx! {
        div { class: "settings-add-form",
            h3 { class: "settings-add-form__title", "Add a category" }
            div { class: "settings-income-row",
                label { class: "field-label",
                    "Category name"
                    input {
                        class: "settings-money-input",
                        style: "width: 190px;",
                        r#type: "text",
                        placeholder: "e.g. Planet Fitness",
                        value: "{name}",
                        disabled: adding(),
                        oninput: move |e| {
                            name.set(e.value());
                            status.set(None);
                        },
                    }
                }
                label { class: "field-label",
                    "Monthly budget ($)"
                    input {
                        class: "settings-money-input settings-money-input--sm",
                        r#type: "text",
                        inputmode: "decimal",
                        value: "{amount_str}",
                        disabled: adding(),
                        oninput: move |e| {
                            amount_str.set(e.value());
                            status.set(None);
                        },
                    }
                }
                label { class: "field-label",
                    "Duration"
                    select {
                        class: "settings-money-input",
                        style: "width: 195px;",
                        value: if one_month_only() { "one_month" } else { "permanent" },
                        disabled: adding(),
                        onchange: move |e| one_month_only.set(e.value() == "one_month"),
                        option { value: "permanent", "Permanent (every month)" }
                        option { value: "one_month", "This month only (auto-retire)" }
                    }
                }
                label { class: "field-label", style: "flex-direction: row; align-items: center; gap: 0.4rem; padding-bottom: 0.45rem;",
                    input {
                        r#type: "checkbox",
                        checked: is_assumed(),
                        disabled: adding(),
                        onchange: move |e| is_assumed.set(e.checked()),
                    }
                    "Assumed expense"
                }
                if is_assumed() {
                    label { class: "field-label",
                        "Bills"
                        input {
                            class: "settings-bills-input",
                            r#type: "number",
                            min: "1",
                            max: "31",
                            placeholder: "1",
                            value: "{bills_str}",
                            disabled: adding(),
                            oninput: move |e| bills_str.set(e.value()),
                        }
                    }
                }
                button {
                    class: "pull-btn",
                    r#type: "button",
                    disabled: adding(),
                    onclick: on_add,
                    if adding() { "Adding…" } else { "+ Add category" }
                }
            }
            SettingsStatus { status: status.read().clone() }
        }
    }
}

#[component]
fn SettingsStatus(status: Option<Result<String, String>>) -> Element {
    match status {
        None => rsx! {},
        Some(Ok(msg)) => rsx! {
            p { class: "pull-status pull-status--ok", role: "status", style: "margin: 0.5rem 0 0;", "{msg}" }
        },
        Some(Err(msg)) => rsx! {
            p { class: "pull-status pull-status--err", role: "alert", style: "margin: 0.5rem 0 0;", "{msg}" }
        },
    }
}

fn default_category_draft(cat: &BudgetCategorySettingDto) -> CategoryDraft {
    CategoryDraft {
        amount_str: format!("{:.2}", cat.amount.as_decimal()),
        is_assumed_expense: cat.is_assumed_expense,
        expected_bills_str: cat
            .expected_bills
            .map_or_else(String::new, |n| n.to_string()),
        saving: false,
        status: None,
    }
}

/// Validate a row's draft inputs and persist via [`save_category_setting`],
/// syncing normalized server values back into `drafts` and dropping the write
/// lock before notifying `on_saved`.
async fn run_category_save(
    id: String,
    fallback: CategoryDraft,
    mut drafts: Signal<HashMap<String, CategoryDraft>>,
    on_saved: EventHandler<()>,
) {
    let cur = drafts
        .read()
        .get(&id)
        .cloned()
        .unwrap_or_else(|| fallback.clone());
    if cur.saving {
        return;
    }
    let req = match build_category_request(&id, &cur) {
        Ok(r) => r,
        Err(msg) => {
            drafts.write().entry(id).or_insert(fallback).status = Some(Err(msg));
            return;
        }
    };

    {
        let mut map = drafts.write();
        let d = map.entry(id.clone()).or_insert_with(|| fallback.clone());
        d.saving = true;
        d.status = None;
    }

    match save_category_setting(req).await {
        Ok(saved) => {
            {
                let mut map = drafts.write();
                let d = map.entry(id).or_insert(fallback);
                d.amount_str = format!("{:.2}", saved.amount.as_decimal());
                d.is_assumed_expense = saved.is_assumed_expense;
                d.expected_bills_str = saved
                    .expected_bills
                    .map_or_else(String::new, |n| n.to_string());
                d.saving = false;
                d.status = Some(Ok("Saved".to_owned()));
            }
            on_saved.call(());
        }
        Err(e) => {
            let mut map = drafts.write();
            let d = map.entry(id).or_insert(fallback);
            d.saving = false;
            d.status = Some(Err(format!("{e}")));
        }
    }
}

async fn run_category_retire_or_restore(
    id: String,
    restore: bool,
    fallback: CategoryDraft,
    mut drafts: Signal<HashMap<String, CategoryDraft>>,
    on_saved: EventHandler<()>,
) {
    {
        let mut map = drafts.write();
        let d = map.entry(id.clone()).or_insert_with(|| fallback.clone());
        if d.saving {
            return;
        }
        d.saving = true;
        d.status = None;
    }

    let result = if restore {
        restore_category(id.clone()).await
    } else {
        retire_category(id.clone()).await
    };

    match result {
        Ok(_) => {
            {
                let mut map = drafts.write();
                let d = map.entry(id).or_insert(fallback);
                d.saving = false;
                d.status = Some(Ok(if restore {
                    "Restored".to_owned()
                } else {
                    "Retires next mo.".to_owned()
                }));
            }
            on_saved.call(());
        }
        Err(e) => {
            let mut map = drafts.write();
            let d = map.entry(id).or_insert(fallback);
            d.saving = false;
            d.status = Some(Err(format!("{e}")));
        }
    }
}

fn build_category_request(
    id: &str,
    cur: &CategoryDraft,
) -> Result<UpdateCategorySettingRequest, String> {
    let amount = parse_money_input(&cur.amount_str)?;
    let expected_bills = if cur.is_assumed_expense && !cur.expected_bills_str.trim().is_empty() {
        match cur.expected_bills_str.trim().parse::<i32>() {
            Ok(n) if (1..=31).contains(&n) => Some(n),
            _ => return Err("Bills must be 1–31".to_owned()),
        }
    } else {
        None
    };
    Ok(UpdateCategorySettingRequest {
        category_id: id.to_owned(),
        amount,
        is_assumed_expense: cur.is_assumed_expense,
        expected_bills,
    })
}

/// Parse a user-typed non-negative US dollar input into exact-cent [`Money`]
/// (`BUDGET-MONEY-1`). Accepts optional `$` and thousands commas.
fn parse_money_input(raw: &str) -> Result<Money, String> {
    let cleaned = raw.trim().trim_start_matches('$').replace(',', "");
    if cleaned.is_empty() {
        return Err("Enter a dollar amount".to_owned());
    }
    let dec =
        Decimal::from_str(&cleaned).map_err(|_| "Enter a valid number (e.g. 500.00)".to_owned())?;
    if dec.is_sign_negative() {
        return Err("Amount cannot be negative".to_owned());
    }
    let money = Money::from_decimal(dec);
    if money.round_to_cents() != money {
        return Err("Use at most 2 decimal places".to_owned());
    }
    Ok(money)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn parse_money_input_handles_currency_symbols_commas_and_rejects_invalid() {
        assert_eq!(
            parse_money_input("$6,000.00").expect("valid"),
            Money::from_minor(600_000)
        );
        assert_eq!(
            parse_money_input(" 500 ").expect("valid"),
            Money::from_minor(50_000)
        );
        assert!(parse_money_input("-10.00").is_err());
        assert!(parse_money_input("10.005").is_err());
        assert!(parse_money_input("abc").is_err());
    }
}
