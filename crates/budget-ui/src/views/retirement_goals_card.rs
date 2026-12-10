//! "Retirement goals" card on `/account` (`docs/PORTFOLIO_REVIEW_REDESIGN.md`
//! stages 1–2): the goals profile form, the per-investment-account profile
//! editor ([`super::retirement_accounts`]), and two read-only figures computed
//! in code — the ledger's trailing cash flow and the daily account snapshots.
//!
//! Every field is optional; blank means "not set". The server parses and
//! validates (`ARCH-BOUNDARY-VALIDATION-1`) and the card shows its message
//! as is (`RUST-DIOXUS-13`). Withdrawals are a variable percentage OF THE
//! BALANCE each year (not a fixed-dollar rule); the card shows the monthly
//! equivalent next to the annual range.

use dioxus::prelude::*;

use super::retirement_accounts::AccountProfilesTable;
use super::retirement_projections::ProjectionsSection;
use crate::services::retirement_goals::{
    CashFlowDto, GoalsFormDto, RetirementGoalsPageDto, SnapshotStatusDto, TriState,
    get_retirement_goals, monthly_withdrawal_hint, save_retirement_goals,
};

/// The card.
#[component]
#[must_use]
pub fn RetirementGoalsCard() -> Element {
    let refresh = use_signal(|| 0_u32);
    let page = use_resource(move || {
        let _ = refresh();
        async move { get_retirement_goals().await }
    });

    rsx! {
        section { class: "account-card account-card--wide",
            h2 { class: "account-card__title", "Retirement goals" }
            p { class: "account-card__lead",
                "Everything here is optional. Blank means not set; the portfolio review "
                "will only use what you fill in."
            }
            match &*page.read() {
                None => rsx! { p { class: "loading-text", "Loading retirement goals…" } },
                Some(Err(e)) => rsx! {
                    p { class: "account-card__error", role: "alert",
                        "Could not load retirement goals: {e}"
                    }
                },
                Some(Ok(dto)) => rsx! { GoalsBody { dto: dto.clone(), refresh } },
            }
        }
    }
}

#[component]
fn GoalsBody(dto: RetirementGoalsPageDto, refresh: Signal<u32>) -> Element {
    let goals_saved = use_signal(|| 0_u32);
    rsx! {
        GoalsForm { initial: dto.goals.clone(), saved: dto.goals_saved, save_count: goals_saved }
        h3 { class: "account-card__title", style: "margin-top: 1.5rem;", "Investment accounts" }
        AccountProfilesTable {
            rows: dto.accounts.clone(),
            kinds: dto.kinds.clone(),
            default_access_age: dto.default_access_age.clone(),
            refresh,
        }
        h3 { class: "account-card__title", style: "margin-top: 1.5rem;", "From your data" }
        CashFlowLine { cash_flow: dto.cash_flow.clone() }
        SnapshotLine { status: dto.snapshots.clone() }
        ProjectionsSection { goals_saved, profiles_saved: refresh }
    }
}

/// A row of fields that wraps.
const ROW_STYLE: &str = "display: flex; flex-wrap: wrap; gap: 0.75rem; margin-bottom: 0.75rem;";

#[component]
fn GoalsForm(initial: GoalsFormDto, saved: bool, mut save_count: Signal<u32>) -> Element {
    let form = use_signal(|| initial.clone());
    let mut saving = use_signal(|| false);
    let mut banner: Signal<Option<Result<String, String>>> = use_signal(|| None);
    let mut form_w = form;

    let on_save = move |_| {
        if saving() {
            return;
        }
        saving.set(true);
        banner.set(None);
        let submitted = form();
        spawn(async move {
            match save_retirement_goals(submitted).await {
                Ok(stored) => {
                    form_w.set(stored);
                    banner.set(Some(Ok("Goals saved.".to_owned())));
                    // Recompute the projections from the saved goals.
                    save_count += 1;
                }
                Err(e) => banner.set(Some(Err(format!("Not saved: {e}")))),
            }
            saving.set(false);
        });
    };

    let f = form();
    let monthly_low = monthly_withdrawal_hint(&f.withdrawal_low_pct);
    let monthly_high = monthly_withdrawal_hint(&f.withdrawal_high_pct);
    let monthly_hint = match (monthly_low, monthly_high) {
        (Some(l), Some(h)) if l != h => format!("≈ {l}–{h}% of the balance a month"),
        (Some(x), _) | (None, Some(x)) => format!("≈ {x}% of the balance a month"),
        (None, None) => String::new(),
    };

    rsx! {
        if !saved {
            p { class: "text-muted", "No goals saved yet." }
        }
        div { style: ROW_STYLE,
            {text_field(form, "Birth year", "e.g. 1985", |f| &f.birth_year, |f, v| f.birth_year = v)}
            {text_field(form, "Retire at age (low)", "e.g. 55", |f| &f.retirement_age_low, |f, v| f.retirement_age_low = v)}
            {text_field(form, "Retire at age (high)", "e.g. 60", |f| &f.retirement_age_high, |f, v| f.retirement_age_high = v)}
        }
        div { style: ROW_STYLE,
            {text_field(form, "Net monthly spending, low ($)", "e.g. 6000", |f| &f.spending_low, |f, v| f.spending_low = v)}
            {text_field(form, "Net monthly spending, high ($)", "e.g. 8000", |f| &f.spending_high, |f, v| f.spending_high = v)}
            {text_field(form, "In dollars of year", "e.g. 2026", |f| &f.spending_base_year, |f, v| f.spending_base_year = v)}
            {text_field(form, "Inflation (% a year)", "e.g. 3", |f| &f.inflation_pct, |f, v| f.inflation_pct = v)}
        }
        div { style: ROW_STYLE,
            {text_field(form, "Nominal return, low (% a year)", "e.g. 6", |f| &f.return_low_pct, |f, v| f.return_low_pct = v)}
            {text_field(form, "Nominal return, high (% a year)", "e.g. 8", |f| &f.return_high_pct, |f, v| f.return_high_pct = v)}
            {text_field(form, "Tax rate in retirement (%)", "e.g. 15", |f| &f.tax_rate_pct, |f, v| f.tax_rate_pct = v)}
        }
        div { style: ROW_STYLE,
            {text_field(form, "Withdrawal, low (% of balance a year)", "e.g. 5", |f| &f.withdrawal_low_pct, |f, v| f.withdrawal_low_pct = v)}
            {text_field(form, "Withdrawal, high (% of balance a year)", "e.g. 6", |f| &f.withdrawal_high_pct, |f, v| f.withdrawal_high_pct = v)}
        }
        p { class: "account-card__hint", style: "margin-top: 0;",
            "Variable-percentage withdrawal: each year takes this share of the balance at that time. "
            if !monthly_hint.is_empty() { strong { "{monthly_hint}" } }
        }
        div { style: ROW_STYLE,
            {text_field(form, "Employer 401(k) match (as written)", "e.g. 100% of the first 4%", |f| &f.match_text, |f, v| f.match_text = v)}
            {text_field(form, "Match (% of contributions)", "e.g. 100", |f| &f.match_pct, |f, v| f.match_pct = v)}
            {text_field(form, "Match cap (% of pay)", "e.g. 4", |f| &f.match_cap_pct, |f, v| f.match_cap_pct = v)}
        }
        div { style: ROW_STYLE,
            {tri_field(form, "Count Social Security?", |f| f.include_social_security, |f, v| f.include_social_security = v)}
            {text_field(form, "Social Security ($ a month)", "", |f| &f.social_security_monthly, |f, v| f.social_security_monthly = v)}
            {tri_field(form, "Count a pension?", |f| f.include_pension, |f, v| f.include_pension = v)}
            {text_field(form, "Pension ($ a month)", "", |f| &f.pension_monthly, |f, v| f.pension_monthly = v)}
            {tri_field(form, "Count partner income?", |f| f.include_partner_income, |f, v| f.include_partner_income = v)}
            {text_field(form, "Partner income ($ a month)", "", |f| &f.partner_income_monthly, |f, v| f.partner_income_monthly = v)}
        }
        div { style: ROW_STYLE,
            {area_field(form, "Target allocation", "e.g. 90% stocks / 10% bonds", |f| &f.target_allocation, |f, v| f.target_allocation = v)}
            {area_field(form, "Standing rules", "Rules the review should always respect", |f| &f.standing_rules, |f, v| f.standing_rules = v)}
        }
        div { class: "settings-income-row",
            button {
                class: "pull-btn",
                r#type: "button",
                disabled: saving(),
                onclick: on_save,
                if saving() { "Saving…" } else { "Save goals" }
            }
        }
        if let Some(res) = banner() {
            match res {
                Ok(msg) => rsx! { p { class: "pull-status pull-status--ok", "{msg}" } },
                Err(msg) => rsx! { p { class: "pull-status pull-status--err", role: "alert", "{msg}" } },
            }
        }
    }
}

type Getter = fn(&GoalsFormDto) -> &String;
type Setter = fn(&mut GoalsFormDto, String);

fn text_field(
    mut form: Signal<GoalsFormDto>,
    label: &'static str,
    placeholder: &'static str,
    get: Getter,
    set: Setter,
) -> Element {
    let value = get(&form.read()).clone();
    rsx! {
        label { class: "field-label",
            "{label}"
            input {
                r#type: "text",
                class: "settings-money-input",
                placeholder,
                value: "{value}",
                oninput: move |e| set(&mut form.write(), e.value()),
            }
        }
    }
}

fn area_field(
    mut form: Signal<GoalsFormDto>,
    label: &'static str,
    placeholder: &'static str,
    get: Getter,
    set: Setter,
) -> Element {
    let value = get(&form.read()).clone();
    rsx! {
        label { class: "field-label", style: "flex: 1 1 18rem;",
            "{label}"
            textarea {
                class: "upload-textarea",
                rows: "3",
                placeholder,
                value: "{value}",
                oninput: move |e| set(&mut form.write(), e.value()),
            }
        }
    }
}

fn tri_field(
    mut form: Signal<GoalsFormDto>,
    label: &'static str,
    get: fn(&GoalsFormDto) -> TriState,
    set: fn(&mut GoalsFormDto, TriState),
) -> Element {
    let value = tri_code(get(&form.read()));
    rsx! {
        label { class: "field-label",
            "{label}"
            select {
                value: "{value}",
                onchange: move |e| set(&mut form.write(), tri_parse(&e.value())),
                option { value: "", selected: value.is_empty(), "Not set" }
                option { value: "yes", selected: value == "yes", "Yes" }
                option { value: "no", selected: value == "no", "No" }
            }
        }
    }
}

/// The `<select>` value for a tri-state answer.
#[must_use]
pub(super) fn tri_code(v: TriState) -> &'static str {
    match v {
        None => "",
        Some(true) => "yes",
        Some(false) => "no",
    }
}

/// The tri-state answer for a `<select>` value.
#[must_use]
pub(super) fn tri_parse(raw: &str) -> TriState {
    match raw {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

#[component]
fn CashFlowLine(cash_flow: Option<CashFlowDto>) -> Element {
    let Some(cf) = cash_flow else {
        return rsx! { p { class: "text-muted", "Ledger cash flow is not available right now." } };
    };
    if cf.months_observed == 0 {
        return rsx! {
            p { class: "text-muted", "Ledger cash flow ({cf.window}): no ledger months in this window yet." }
        };
    }
    let income = cf
        .avg_monthly_income
        .clone()
        .unwrap_or_else(|| "—".to_owned());
    let spending = cf
        .avg_monthly_spending
        .clone()
        .unwrap_or_else(|| "—".to_owned());
    let rate = cf
        .savings_rate_pct
        .clone()
        .map_or_else(|| "— (no posted income)".to_owned(), |r| format!("{r}%"));
    rsx! {
        p { class: "text-muted",
            strong { "Ledger cash flow " }
            "({cf.window}, {cf.months_observed} of 12 months): "
            "average income ${income} a month, average spending ${spending} a month, savings rate {rate}. "
            "Income counts only once it has posted."
        }
    }
}

#[component]
fn SnapshotLine(status: Option<SnapshotStatusDto>) -> Element {
    let text = match status {
        None => "Daily account values are not available right now.".to_owned(),
        Some(SnapshotStatusDto {
            last_date: None, ..
        }) => "No daily account values saved yet. The app saves one per account per day when \
             you open the portfolio page."
            .to_owned(),
        Some(SnapshotStatusDto {
            last_date: Some(d),
            accounts_on_last_date,
            days_in_last_30,
        }) => format!(
            "Daily account values: last saved {d} ({accounts_on_last_date} {}); \
             {days_in_last_30} of the last 30 days have values. Saved once a day when you open \
             the portfolio page.",
            if accounts_on_last_date == 1 {
                "account"
            } else {
                "accounts"
            }
        ),
    };
    rsx! { p { class: "text-muted", strong { "Snapshots " } "{text}" } }
}
