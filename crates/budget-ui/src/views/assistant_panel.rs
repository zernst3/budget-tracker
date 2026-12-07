//! Natural-language Budget Assistant panel (Propose -> 1-click Confirm).
//!
//! Lives in `views/` (not `components/`) per `RUST-DIOXUS-1` because it invokes
//! server functions (`propose_budget_action` / `confirm_budget_action`).
//! Composed directly into [`crate::views::LedgerView`] so confirming an action
//! refreshes the Ledger and Envelope Summary immediately.

use dioxus::prelude::*;

use crate::services::{
    AssistantProposalDto, BudgetActionDto, confirm_budget_action, propose_budget_action,
};
use crate::views::ledger::fmt_currency;

/// Propose -> 1-click Confirm natural-language Budget Assistant panel.
#[component]
#[must_use]
pub fn BudgetAssistantPanel(
    /// Bumped after a confirmed mutation so the parent Ledger + Envelope
    /// Summary refetch immediately.
    on_applied: EventHandler<()>,
) -> Element {
    let mut instruction = use_signal(String::new);
    let mut proposing = use_signal(|| false);
    let mut confirming = use_signal(|| false);
    let mut proposal = use_signal(|| Option::<AssistantProposalDto>::None);
    let mut status = use_signal(|| Option::<Result<String, String>>::None);

    let on_submit = move |evt: FormEvent| {
        evt.prevent_default();
        if *proposing.read() || *confirming.read() {
            return;
        }
        let text = instruction.read().trim().to_owned();
        if text.is_empty() {
            status.set(Some(Err(
                "Type an instruction first (e.g. \"Add a $3,000 piano placeholder on 2026-12-15\")."
                    .to_owned(),
            )));
            return;
        }
        proposing.set(true);
        proposal.set(None);
        status.set(Some(Ok("Analyzing instruction…".to_owned())));
        spawn(async move {
            match propose_budget_action(text).await {
                Ok(p) => {
                    status.set(None);
                    proposal.set(Some(p));
                }
                Err(e) => status.set(Some(Err(format!("Assistant error: {e}")))),
            }
            proposing.set(false);
        });
    };

    let on_confirm = move |_| {
        if *confirming.read() {
            return;
        }
        let Some(current) = proposal.read().clone() else {
            return;
        };
        if matches!(current.action, BudgetActionDto::Clarify { .. }) {
            return;
        }
        confirming.set(true);
        status.set(Some(Ok("Applying action…".to_owned())));
        spawn(async move {
            match confirm_budget_action(current.action).await {
                Ok(res) => {
                    proposal.set(None);
                    instruction.set(String::new());
                    status.set(Some(Ok(res.message)));
                    on_applied.call(());
                }
                Err(e) => status.set(Some(Err(format!("Could not apply action: {e}")))),
            }
            confirming.set(false);
        });
    };

    let busy = *proposing.read() || *confirming.read();

    rsx! {
        section { class: "assistant-card",
            form { class: "assistant-card__row", onsubmit: on_submit,
                textarea {
                    class: "assistant-card__input assistant-card__textarea",
                    rows: "2",
                    value: "{instruction}",
                    disabled: busy,
                    oninput: move |e| {
                        instruction.set(e.value());
                        // Clear any prior proposal so editing the prompt cannot confirm a stale action.
                        if proposal.read().is_some() {
                            proposal.set(None);
                        }
                    },
                    placeholder: "Ask Budget Assistant or paste an Amazon/order confirmation email — e.g. \"Add this Amazon order as a pending payment\"",
                }
                button {
                    class: "pull-btn",
                    r#type: "submit",
                    disabled: busy,
                    if *proposing.read() { "Thinking…" } else { "Ask Assistant" }
                }
            }

            if let Some(prop) = &*proposal.read() {
                ProposalPreview {
                    proposal: prop.clone(),
                    confirming: *confirming.read(),
                    on_confirm,
                    on_cancel: move |_| {
                        proposal.set(None);
                        status.set(None);
                    },
                }
            }

            AssistantStatus { status: status.read().clone() }
        }
    }
}

#[component]
fn AssistantStatus(status: Option<Result<String, String>>) -> Element {
    match status {
        None => rsx! {},
        Some(Ok(msg)) => rsx! {
            p {
                class: "pull-status pull-status--ok",
                role: "status",
                style: "margin: 0.5rem 0 0;",
                "{msg}"
            }
        },
        Some(Err(msg)) => rsx! {
            p {
                class: "pull-status pull-status--err",
                role: "alert",
                style: "margin: 0.5rem 0 0;",
                "{msg}"
            }
        },
    }
}

#[component]
fn ProposalPreview(
    proposal: AssistantProposalDto,
    confirming: bool,
    on_confirm: EventHandler<MouseEvent>,
    on_cancel: EventHandler<MouseEvent>,
) -> Element {
    let is_read_only = matches!(
        proposal.action,
        BudgetActionDto::Clarify { .. } | BudgetActionDto::AnswerQuestion { .. }
    );
    let details = format_action_details(&proposal.action);

    let batch_items = match &proposal.action {
        BudgetActionDto::CreateExpectedPlaceholders { items } => Some(items.as_slice()),
        _ => None,
    };

    rsx! {
        div { class: "assistant-proposal",
            div { class: "assistant-proposal__body",
                p { class: "assistant-proposal__summary", "{proposal.summary}" }
                p { class: "assistant-proposal__meta",
                    "{details} · model: {proposal.model_used}"
                }
                if let Some(items) = batch_items {
                    ul { class: "assistant-batch-list",
                        for (idx, item) in items.iter().enumerate() {
                            li { key: "{idx}-{item.date}-{item.description}",
                                span { class: "assistant-batch-list__date", "{item.date}" }
                                " · "
                                span { class: "assistant-batch-list__desc", "{item.description}" }
                                " · "
                                span { class: "assistant-batch-list__cat", "{item.category_name}" }
                                " · "
                                span { class: "amount--negative", "-{fmt_currency(item.amount)}" }
                            }
                        }
                    }
                }
            }
            div { class: "assistant-proposal__actions",
                if !is_read_only {
                    button {
                        class: "triage-btn",
                        r#type: "button",
                        disabled: confirming,
                        onclick: move |e| on_confirm.call(e),
                        if confirming { "Applying…" } else { "Confirm & Apply" }
                    }
                }
                button {
                    class: "btn--ghost",
                    r#type: "button",
                    disabled: confirming,
                    onclick: move |e| on_cancel.call(e),
                    if is_read_only { "Dismiss" } else { "Cancel" }
                }
            }
        }
    }
}

/// Format exact Decimal/date/fund parameters for human inspection before Confirm.
fn format_action_details(action: &BudgetActionDto) -> String {
    match action {
        BudgetActionDto::CreateExpectedPlaceholder {
            date,
            amount,
            description,
            category_name,
            ..
        } => format!(
            "Pending expense · {date} · -{} · {category_name} · \"{description}\"",
            fmt_currency(*amount)
        ),
        BudgetActionDto::CreateExpectedPlaceholders { items } => {
            let total: budget_domain::Money = items.iter().map(|i| i.amount).sum();
            format!(
                "Batch pending expenses · {} item(s) · -{} total (duplicates already pending are auto-skipped)",
                items.len(),
                fmt_currency(total)
            )
        }
        BudgetActionDto::RecordLargePurchaseSpread {
            date,
            amount,
            description,
            fund_name,
            months,
            ..
        } => format!(
            "Spread purchase · {date} · {} over {months} months via {fund_name} · \"{description}\"",
            fmt_currency(*amount)
        ),
        BudgetActionDto::ContributeToFund {
            date,
            amount,
            fund_name,
            ..
        } => format!(
            "Fund contribution · {date} · {} from Rolling Other -> {fund_name}",
            fmt_currency(*amount)
        ),
        BudgetActionDto::CreateSavingsFund { name } => {
            format!("New savings fund · \"{name}\" (starts at $0.00)")
        }
        BudgetActionDto::MatchPlaceholder {
            placeholder_desc,
            real_desc,
            ..
        } => format!("Match placeholder \"{placeholder_desc}\" -> \"{real_desc}\""),
        BudgetActionDto::CreateSettledTransaction {
            date,
            amount,
            description,
            category_name,
            ..
        } => format!(
            "Settled expense · {date} · -{amt} · {category_name} · \"{description}\"",
            amt = fmt_currency(*amount)
        ),
        BudgetActionDto::DeleteTransaction {
            description,
            amount,
            ..
        } => format!(
            "Delete transaction · {} · \"{description}\"",
            fmt_currency(*amount)
        ),
        BudgetActionDto::AnswerQuestion { .. } => {
            "Answered from Budget Tracker documentation".to_owned()
        }
        BudgetActionDto::Clarify { .. } => "Clarification needed (no changes queued)".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use budget_domain::Money;
    use rust_decimal::Decimal;

    use super::*;

    #[test]
    fn format_action_details_renders_exact_currency_for_spread() {
        let details = format_action_details(&BudgetActionDto::RecordLargePurchaseSpread {
            date: "2026-12-05".to_owned(),
            amount: Money::from_decimal(Decimal::from(3000)),
            description: "Digital piano".to_owned(),
            fund_id: "buf-1".to_owned(),
            fund_name: "Emergency Buffer".to_owned(),
            months: 4,
        });
        assert!(details.contains("$3,000.00"));
        assert!(details.contains("4 months"));
        assert!(details.contains("Emergency Buffer"));
    }
}
