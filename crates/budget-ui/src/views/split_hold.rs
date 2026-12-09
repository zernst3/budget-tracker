//! `/pending`: split one payment into parts, or mark it as held money
//! (`docs/PLAID_SYNC_DESIGN.md` §2.11).
//!
//! The sublet case: one $3,308.71 payment is $678.71 of December rent (income)
//! plus a $2,630.00 refundable deposit (held, never income). Split it into those
//! two parts, then triage the rent as income and hold the deposit. When the
//! deposit is returned, hold the outgoing payment under the same name and the
//! balance on `/portfolio` closes at zero.
//!
//! The parsing is plain functions so it is unit-tested; the server re-checks
//! every rule (the parts must add up to the cent).

use std::str::FromStr;

use dioxus::prelude::*;
use rust_decimal::Decimal;

use budget_domain::Money;

use crate::services::{hold_transaction, split_transaction, undo_split_or_hold};
use crate::views::ledger::fmt_currency;

/// The most parts the form offers (the server allows the same).
const MAX_PARTS: usize = 10;

/// The "Split or hold" panel under one inbox row.
///
/// `amount` is the row's signed amount; the user types part amounts as plain
/// positive dollars and they take the row's sign. `held_labels` are the names
/// already in use, offered as suggestions so a return joins its balance.
/// `on_done` fires after any successful change; the page re-fetches the inbox.
#[component]
pub fn SplitHoldPanel(
    row_id: String,
    amount: Money,
    is_split_part: bool,
    held_labels: Vec<String>,
    on_done: EventHandler<()>,
) -> Element {
    let mut label = use_signal(String::new);
    let mut note = use_signal(String::new);
    let mut parts = use_signal(|| vec![String::new(), String::new()]);
    let mut error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);

    let datalist_id = format!("held-labels-{row_id}");
    let total = amount.abs();
    let remaining = remaining_after(&parts.read(), total);

    let id_hold = row_id.clone();
    let on_hold = move |_| {
        let id = id_hold.clone();
        let name = label.read().trim().to_owned();
        if name.is_empty() {
            error.set(Some(
                "Name the held money, for example \"Sublet security deposit\".".to_owned(),
            ));
            return;
        }
        let comment = Some(note.read().clone());
        busy.set(true);
        spawn(async move {
            match hold_transaction(id, name, comment).await {
                Ok(()) => on_done.call(()),
                Err(e) => error.set(Some(format!("Could not hold: {e}"))),
            }
            busy.set(false);
        });
    };

    let id_split = row_id.clone();
    let on_split = move |_| {
        let id = id_split.clone();
        let parsed = match parse_parts(&parts.read(), amount) {
            Ok(p) => p,
            Err(msg) => {
                error.set(Some(msg));
                return;
            }
        };
        busy.set(true);
        spawn(async move {
            match split_transaction(id, parsed).await {
                Ok(_) => on_done.call(()),
                Err(e) => error.set(Some(format!("Could not split: {e}"))),
            }
            busy.set(false);
        });
    };

    let id_undo = row_id.clone();
    let on_undo = move |_| {
        let id = id_undo.clone();
        busy.set(true);
        spawn(async move {
            match undo_split_or_hold(id).await {
                Ok(()) => on_done.call(()),
                Err(e) => error.set(Some(format!("Could not undo the split: {e}"))),
            }
            busy.set(false);
        });
    };

    rsx! {
        div { class: "split-hold",
            if let Some(msg) = error() {
                p { class: "text-error", role: "alert", "{msg}" }
            }

            // -- Held money --
            fieldset { class: "split-hold__group",
                legend { "Held money (owed back, never income or an expense)" }
                p { class: "text-muted split-hold__hint",
                    "For money that is not yours to spend, like a security deposit you will return, or money you paid out that will come back. Use the same name for the return; Portfolio shows what is still held."
                }
                div { class: "split-hold__row",
                    label { class: "field-label",
                        "Name"
                        input {
                            r#type: "text",
                            list: "{datalist_id}",
                            maxlength: "80",
                            value: "{label}",
                            placeholder: "Sublet security deposit",
                            oninput: move |e: FormEvent| label.set(e.value()),
                        }
                    }
                    datalist { id: "{datalist_id}",
                        for name in held_labels.iter() {
                            option { key: "{name}", value: "{name}" }
                        }
                    }
                    label { class: "field-label",
                        "Note (optional)"
                        input {
                            r#type: "text",
                            value: "{note}",
                            oninput: move |e: FormEvent| note.set(e.value()),
                        }
                    }
                    button {
                        r#type: "button",
                        class: "triage-btn",
                        disabled: busy(),
                        onclick: on_hold,
                        "Hold"
                    }
                }
            }

            // -- Split --
            if is_split_part {
                div { class: "split-hold__row",
                    span { class: "text-muted",
                        "This is one part of a split payment. Undo the split to put the whole payment back here."
                    }
                    button {
                        r#type: "button",
                        class: "btn--ghost",
                        disabled: busy(),
                        onclick: on_undo,
                        "Undo split"
                    }
                }
            } else {
                fieldset { class: "split-hold__group",
                    legend { "Split into parts ({fmt_currency(total)} in all)" }
                    p { class: "text-muted split-hold__hint",
                        "Each part comes back here to be triaged on its own (income, an expense, held money). The parts must add up to the payment."
                    }
                    div { class: "split-hold__row",
                        for (i, value) in parts.read().iter().cloned().enumerate() {
                            label { class: "field-label", key: "{i}",
                                "Part {i + 1}"
                                input {
                                    r#type: "text",
                                    inputmode: "decimal",
                                    style: "width: 110px;",
                                    value: "{value}",
                                    placeholder: "0.00",
                                    oninput: move |e: FormEvent| {
                                        if let Some(slot) = parts.write().get_mut(i) {
                                            *slot = e.value();
                                        }
                                    },
                                }
                            }
                        }
                        if parts.read().len() < MAX_PARTS {
                            button {
                                r#type: "button",
                                class: "btn--ghost",
                                onclick: move |_| parts.write().push(String::new()),
                                "Add a part"
                            }
                        }
                    }
                    div { class: "split-hold__row",
                        span { class: "split-hold__remaining",
                            match remaining {
                                Some(r) if r.is_zero() => "Adds up.".to_owned(),
                                Some(r) if r.is_negative() => format!("{} too much", fmt_currency(r.abs())),
                                Some(r) => format!("{} left to assign", fmt_currency(r)),
                                None => "Enter dollar amounts, like 678.71".to_owned(),
                            }
                        }
                        button {
                            r#type: "button",
                            class: "triage-btn",
                            disabled: busy() || remaining != Some(Money::ZERO),
                            onclick: on_split,
                            "Split"
                        }
                    }
                }
            }
        }
    }
}

/// One typed part as positive dollars with at most two decimals; blank is `None`.
fn parse_dollars(raw: &str) -> Result<Option<Money>, String> {
    let cleaned = raw.trim().trim_start_matches('$').replace(',', "");
    if cleaned.is_empty() {
        return Ok(None);
    }
    let dec = Decimal::from_str(&cleaned)
        .map_err(|_| format!("\"{}\" is not a dollar amount", raw.trim()))?;
    let money = Money::from_decimal(dec);
    if dec.is_sign_negative() || money.is_zero() {
        return Err(
            "Type each part as a positive amount; it takes the payment's direction.".to_owned(),
        );
    }
    if money.round_to_cents() != money {
        return Err("Use at most 2 decimal places.".to_owned());
    }
    Ok(Some(money))
}

/// What is left to assign: `total` (positive) minus the typed parts. `None`
/// while any typed part is not a valid amount.
fn remaining_after(inputs: &[String], total: Money) -> Option<Money> {
    inputs
        .iter()
        .try_fold(total, |left, raw| match parse_dollars(raw) {
            Ok(Some(part)) => Some(left - part),
            Ok(None) => Some(left),
            Err(_) => None,
        })
}

/// The parts to send: each typed amount with the payment's sign, blanks
/// skipped. Needs at least two parts adding up to the payment.
fn parse_parts(inputs: &[String], amount: Money) -> Result<Vec<Money>, String> {
    let mut parts = Vec::new();
    for raw in inputs {
        if let Some(part) = parse_dollars(raw)? {
            parts.push(if amount.is_negative() { -part } else { part });
        }
    }
    if parts.len() < 2 {
        return Err("Enter at least two parts.".to_owned());
    }
    let sum = parts.iter().fold(Money::ZERO, |sum, p| sum + *p);
    if sum != amount.round_to_cents() {
        return Err(format!(
            "The parts add up to {} but the payment is {}.",
            fmt_currency(sum.abs()),
            fmt_currency(amount.abs())
        ));
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn the_sublet_payment_splits_into_rent_and_deposit() {
        let parts = parse_parts(&s(&["678.71", "$2,630.00"]), Money::from_minor(330_871)).unwrap();
        assert_eq!(
            parts,
            vec![Money::from_minor(67_871), Money::from_minor(263_000)]
        );
    }

    #[test]
    fn parts_of_an_outflow_take_its_sign() {
        let parts = parse_parts(&s(&["10", "", "5.50"]), Money::from_minor(-1_550)).unwrap();
        assert_eq!(
            parts,
            vec![Money::from_minor(-1_000), Money::from_minor(-550)]
        );
    }

    #[test]
    fn parts_that_do_not_add_up_or_are_too_few_are_refused() {
        let total = Money::from_minor(330_871);
        assert!(parse_parts(&s(&["678.71", "2630.01"]), total).is_err());
        assert!(parse_parts(&s(&["3308.71", ""]), total).is_err());
        assert!(parse_parts(&s(&["678.711", "2630"]), total).is_err());
        assert!(parse_parts(&s(&["-678.71", "2630"]), total).is_err());
        assert!(parse_parts(&s(&["abc", "2630"]), total).is_err());
    }

    #[test]
    fn remaining_tracks_what_is_left_to_assign() {
        let total = Money::from_minor(330_871);
        assert_eq!(remaining_after(&s(&["", ""]), total), Some(total));
        assert_eq!(
            remaining_after(&s(&["678.71", ""]), total),
            Some(Money::from_minor(263_000))
        );
        assert_eq!(
            remaining_after(&s(&["678.71", "2630"]), total),
            Some(Money::ZERO)
        );
        assert_eq!(
            remaining_after(&s(&["678.71", "2631"]), total),
            Some(Money::from_minor(-100))
        );
        assert_eq!(remaining_after(&s(&["x", "2630"]), total), None);
    }
}
