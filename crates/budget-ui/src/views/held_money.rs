//! `/portfolio`: money you hold that is not yours to spend
//! (`docs/PLAID_SYNC_DESIGN.md` §2.11), e.g. a sublet's security deposit.
//!
//! Held money sits in your bank balance, so Cash and Net Worth above include
//! it; this card says how much of that is owed back. Each name's balance is the
//! sum of its rows: what came in minus what went back. A name at zero is settled.
//! Undo puts one row back in `/pending`.

use dioxus::prelude::*;

use budget_domain::Money;

use crate::services::{HeldBalanceDto, list_held_balances, undo_split_or_hold};
use crate::views::ledger::fmt_currency;

/// The held-money card. Renders nothing while there is no held money.
#[component]
pub fn HeldMoney() -> Element {
    let mut refresh = use_signal(|| 0_u32);
    let mut error = use_signal(|| None::<String>);
    let balances = use_resource(move || {
        let _ = refresh();
        async move { list_held_balances().await }
    });

    let list: Vec<HeldBalanceDto> = match &*balances.read() {
        Some(Ok(list)) if !list.is_empty() => list.clone(),
        Some(Err(e)) => {
            return rsx! {
                p { class: "text-error", role: "alert", "Could not load held money: {e}" }
            };
        }
        _ => return rsx! {},
    };
    let (held_for_others, owed_to_you) = totals(&list);

    rsx! {
        section { class: "portfolio-card held-money", aria_label: "Held money",
            h2 { "Held money" }
            p { class: "text-muted",
                "Money in your accounts that is not yours to spend, or money you paid out that is owed back. Cash and Net Worth above include what you hold; none of it is counted as income or spending."
            }
            if !held_for_others.is_zero() {
                p { "Held for others: " strong { "{fmt_currency(held_for_others)}" } }
            }
            if !owed_to_you.is_zero() {
                p { "Owed back to you: " strong { "{fmt_currency(owed_to_you)}" } }
            }
            if let Some(msg) = error() {
                p { class: "text-error", role: "alert", "{msg}" }
            }
            for balance in list {
                div { class: "held-money__group", key: "{balance.label}",
                    div { class: "held-money__head",
                        strong { "{balance.label}" }
                        span { "{balance_text(balance.balance)}" }
                    }
                    div { class: "table-scroll",
                        table { class: "held-money__rows",
                            tbody {
                                for row in balance.rows {
                                    tr { key: "{row.id}",
                                        td { "{row.date}" }
                                        td { class: "amount", "{fmt_currency(row.amount)}" }
                                        td { "{row.description}" }
                                        td { class: "text-muted col-opt", "{row.comment.clone().unwrap_or_default()}" }
                                        td {
                                            button {
                                                r#type: "button",
                                                class: "btn--ghost",
                                                title: "Not held money after all: put this row back in Pending",
                                                onclick: {
                                                    let id = row.id.clone();
                                                    move |_| {
                                                        let id = id.clone();
                                                        spawn(async move {
                                                            match undo_split_or_hold(id).await {
                                                                Ok(()) => {
                                                                    error.set(None);
                                                                    refresh.set(refresh() + 1);
                                                                }
                                                                Err(e) => error.set(Some(format!("Could not undo: {e}"))),
                                                            }
                                                        });
                                                    }
                                                },
                                                "Undo"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// (held for others, owed back to you), both as positive amounts.
fn totals(list: &[HeldBalanceDto]) -> (Money, Money) {
    list.iter()
        .fold((Money::ZERO, Money::ZERO), |(held, owed), b| {
            if b.balance.is_negative() {
                (held, owed + b.balance.abs())
            } else {
                (held + b.balance, owed)
            }
        })
}

fn balance_text(balance: Money) -> String {
    if balance.is_zero() {
        "settled".to_owned()
    } else if balance.is_negative() {
        format!("{} owed back to you", fmt_currency(balance.abs()))
    } else {
        format!("{} still held", fmt_currency(balance))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bal(label: &str, cents: i64) -> HeldBalanceDto {
        HeldBalanceDto {
            label: label.to_owned(),
            balance: Money::from_minor(cents),
            rows: vec![],
        }
    }

    #[test]
    fn totals_separate_what_you_hold_from_what_you_are_owed() {
        let list = [
            bal("Deposit", 263_000),
            bal("Friend's ticket", -12_000),
            bal("Old", 0),
        ];
        assert_eq!(
            totals(&list),
            (Money::from_minor(263_000), Money::from_minor(12_000))
        );
    }

    #[test]
    fn a_zero_balance_reads_as_settled() {
        assert_eq!(balance_text(Money::ZERO), "settled");
        assert!(balance_text(Money::from_minor(263_000)).ends_with("still held"));
        assert!(balance_text(Money::from_minor(-500)).ends_with("owed back to you"));
    }
}
