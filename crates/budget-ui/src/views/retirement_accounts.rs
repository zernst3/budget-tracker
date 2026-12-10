//! The per-investment-account profile editor inside the "Retirement goals"
//! card: kind, access age, rule-of-55 and notes, one row per account.
//!
//! An account the app knows only by its holdings' label, with no `accounts`
//! row, is listed read-only as "no account record": a profile has to point at
//! a real account (`investment_account_profiles.account_id` is a foreign key),
//! and this card never creates account records by itself.

use dioxus::prelude::*;

use super::retirement_goals_card::{tri_code, tri_parse};
use crate::services::retirement_goals::{
    AccountProfileFormDto, AccountProfileRowDto, KindOptionDto, save_account_profile,
};

/// The table of investment accounts.
#[component]
pub fn AccountProfilesTable(
    rows: Vec<AccountProfileRowDto>,
    kinds: Vec<KindOptionDto>,
    default_access_age: String,
    refresh: Signal<u32>,
) -> Element {
    if rows.is_empty() {
        return rsx! {
            p { class: "text-muted",
                "No investment accounts yet. Accounts appear here once the portfolio has holdings or the ledger has accounts."
            }
        };
    }
    let unlinked = rows.iter().filter(|r| r.account_id.is_none()).count();
    rsx! {
        div { class: "envelope-table-wrap",
            table { class: "envelope-table",
                thead {
                    tr {
                        th { "Account" }
                        th { "Kind" }
                        th { "Access age" }
                        th { "Rule of 55" }
                        th { "Notes" }
                        th { "" }
                    }
                }
                tbody {
                    for row in rows.iter() {
                        ProfileRow {
                            key: "{row.label}",
                            row: row.clone(),
                            kinds: kinds.clone(),
                            default_access_age: default_access_age.clone(),
                            refresh,
                        }
                    }
                }
            }
        }
        if unlinked > 0 {
            p { class: "account-card__hint",
                "{unlinked} account(s) show \"no account record\": the app knows them only from their "
                "holdings, so there is no account to attach a profile to yet."
            }
        }
    }
}

#[component]
fn ProfileRow(
    row: AccountProfileRowDto,
    kinds: Vec<KindOptionDto>,
    default_access_age: String,
    refresh: Signal<u32>,
) -> Element {
    let holdings_note = match row.holdings {
        0 => String::new(),
        1 => " · 1 holding".to_owned(),
        n => format!(" · {n} holdings"),
    };
    let Some(account_id) = row.account_id else {
        return rsx! {
            tr {
                td { "{row.label}" span { class: "text-muted", "{holdings_note}" } }
                td { colspan: "5", class: "text-muted", "No account record" }
            }
        };
    };

    // Pre-fill 59.5 for an account with no saved access age (the UI default;
    // nothing is stored until Save).
    let initial_age = if row.saved || !row.access_age.is_empty() {
        row.access_age.clone()
    } else {
        default_access_age.clone()
    };
    let mut kind = use_signal(|| row.kind.clone());
    let mut access_age = use_signal(|| initial_age);
    let mut rule_of_55 = use_signal(|| row.rule_of_55_eligible);
    let mut notes = use_signal(|| row.notes.clone());
    let mut saving = use_signal(|| false);
    let mut status: Signal<Option<Result<String, String>>> = use_signal(|| None);
    let mut refresh = refresh;

    let on_save = move |_| {
        if saving() {
            return;
        }
        saving.set(true);
        status.set(None);
        let input = AccountProfileFormDto {
            account_id,
            kind: kind(),
            access_age: access_age(),
            rule_of_55_eligible: rule_of_55(),
            notes: notes(),
        };
        spawn(async move {
            match save_account_profile(input).await {
                Ok(_) => {
                    status.set(Some(Ok("Saved".to_owned())));
                    refresh.set(refresh().wrapping_add(1));
                }
                Err(e) => status.set(Some(Err(e.to_string()))),
            }
            saving.set(false);
        });
    };

    let kind_now = kind();
    let rule_now = tri_code(rule_of_55());
    rsx! {
        tr {
            td {
                "{row.label}"
                span { class: "text-muted", "{holdings_note}" }
                if !row.saved { span { class: "text-muted", " · not saved yet" } }
            }
            td {
                select {
                    "aria-label": "Kind for {row.label}",
                    value: "{kind_now}",
                    onchange: move |e| kind.set(e.value()),
                    option { value: "", selected: kind_now.is_empty(), "Not set" }
                    for k in kinds.iter() {
                        option { key: "{k.code}", value: "{k.code}", selected: kind_now == k.code, "{k.label}" }
                    }
                }
            }
            td {
                input {
                    r#type: "text",
                    class: "settings-money-input settings-money-input--sm",
                    "aria-label": "Access age for {row.label}",
                    value: "{access_age}",
                    oninput: move |e| access_age.set(e.value()),
                }
            }
            td {
                select {
                    "aria-label": "Rule of 55 for {row.label}",
                    value: "{rule_now}",
                    onchange: move |e| rule_of_55.set(tri_parse(&e.value())),
                    option { value: "", selected: rule_now.is_empty(), "Not set" }
                    option { value: "yes", selected: rule_now == "yes", "Yes" }
                    option { value: "no", selected: rule_now == "no", "No" }
                }
            }
            td {
                input {
                    r#type: "text",
                    class: "settings-money-input",
                    "aria-label": "Notes for {row.label}",
                    value: "{notes}",
                    oninput: move |e| notes.set(e.value()),
                }
            }
            td {
                button {
                    class: "pull-btn",
                    r#type: "button",
                    disabled: saving(),
                    onclick: on_save,
                    if saving() { "Saving…" } else { "Save" }
                }
                match status() {
                    Some(Ok(msg)) => rsx! { span { class: "pull-status pull-status--ok", " {msg}" } },
                    Some(Err(msg)) => rsx! { span { class: "pull-status pull-status--err", role: "alert", " {msg}" } },
                    None => rsx! {},
                }
            }
        }
    }
}
