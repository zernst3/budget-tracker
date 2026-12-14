//! What one forwarded Amazon email does to the ledger
//! (`docs/AMAZON_EMAIL_INGEST.md`). Pure: the caller looks up the row the
//! email refers to and the month a new row belongs in, then saves what
//! [`plan`] returns.
//!
//! The owner's rule (2026-12-09): an order is spent when it is placed.
//!
//! - **Order** → a new settled charge for the order total on the store card:
//!   counted in Committed and Actual at once, uncategorized, so it waits in the
//!   triage inbox like any bank charge. Ingest never assigns a category.
//! - **Shipment / delivery** → recorded, no change. Amazon's shipment emails
//!   mix items and order numbers across orders, so they cannot say what was
//!   charged.
//! - **Cancellation / refund to the card** with an amount → a settled inflow
//!   on its own row, waiting in triage.
//! - **Refund to the Amazon account balance** → recorded, no change: the
//!   balance works like a gift card and never reaches the card.
//! - Anything the app cannot act on safely → no change, and a review item.
//!
//! Cancellations and refunds are not matched to their order (the emails do not
//! reliably say which part of which order); the owner decides at triage how
//! each counts. Ingest never marks one income.

use chrono::{DateTime, NaiveDate, Utc};

use budget_domain::enums::{TransactionSource, TransactionStatus};
use budget_domain::ids::{AccountId, MonthId, TransactionId, UserId};
use budget_domain::inbound_email::{
    AmazonEmail, InboundEmailKind, InboundEmailOutcome, amazon_inflow_key, amazon_msg_order_key,
    amazon_order_key,
};
use budget_domain::money::Money;
use budget_domain::transaction::Transaction;

/// The row an email would create: its duplicate-check key, and the date whose
/// month it goes in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lookup {
    /// The `plaid_transaction_id` key of the row this email creates.
    pub key: String,
    /// The new row's date.
    pub new_row_date: NaiveDate,
}

/// The lookup a manually confirmed order review needs before [`plan_confirmed_order`].
/// Uses `amazon:<order>` when the email showed an order number, or
/// `amazon:msg:<Message-Id>` when it did not.
#[must_use]
pub fn lookup_for_confirmed_order(
    order_number: Option<&str>,
    message_id: &str,
    date: NaiveDate,
) -> Lookup {
    let key = match order_number {
        Some(n) => amazon_order_key(n),
        None => amazon_msg_order_key(message_id),
    };
    Lookup {
        key,
        new_row_date: date,
    }
}

/// The lookup an email needs before it can be planned, or `None` when it
/// touches no ledger row.
#[must_use]
pub fn lookup_for(email: &AmazonEmail, message_id: &str) -> Option<Lookup> {
    match email {
        AmazonEmail::Order {
            order_number, date, ..
        } => Some(Lookup {
            key: amazon_order_key(order_number),
            new_row_date: *date,
        }),
        AmazonEmail::Cancellation {
            date,
            amount: Some(_),
            ..
        }
        | AmazonEmail::Refund {
            date,
            amount: Some(_),
            to_amazon_balance: false,
            ..
        } => Some(Lookup {
            key: amazon_inflow_key(message_id),
            new_row_date: *date,
        }),
        AmazonEmail::Shipment { .. }
        | AmazonEmail::Cancellation { amount: None, .. }
        | AmazonEmail::Refund { amount: None, .. }
        | AmazonEmail::Refund {
            to_amazon_balance: true,
            ..
        }
        | AmazonEmail::ForwardingConfirmation { .. }
        | AmazonEmail::Unreadable { .. } => None,
    }
}

/// Everything [`plan`] needs besides the email.
#[derive(Debug, Clone)]
pub struct PlanInput<'a> {
    /// The budget's owner.
    pub user_id: UserId,
    /// The store card's ledger account, when configured.
    pub account_id: Option<AccountId>,
    /// The email's `Message-Id`.
    pub message_id: &'a str,
    /// The row found under [`Lookup::key`], if any.
    pub existing: Option<&'a Transaction>,
    /// The open month for [`Lookup::new_row_date`]: `Ok` with its id, or `Err`
    /// with why no row can be written there (closed, future, before tracking).
    pub month: Result<MonthId, String>,
    /// Now (UTC).
    pub now: DateTime<Utc>,
}

/// The ledger change one email makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerChange {
    /// Insert this new row (boxed: a row is large next to `None`).
    Create(Box<Transaction>),
    /// Change nothing.
    None,
}

/// What to save for one email: the ledger change and the record's fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The ledger change.
    pub change: LedgerChange,
    /// What the email was.
    pub kind: InboundEmailKind,
    /// What the app did.
    pub outcome: InboundEmailOutcome,
    /// The order number, when the email shows one.
    pub order_number: Option<String>,
    /// The row created or already present.
    pub transaction_id: Option<TransactionId>,
    /// Why it needs review, or the forwarding confirmation code.
    pub detail: Option<String>,
    /// Positive dollar figure the reader saw for an order-like review item.
    pub suggested_amount: Option<Money>,
}

impl Plan {
    fn review(
        kind: InboundEmailKind,
        order_number: Option<String>,
        why: String,
        suggested_amount: Option<Money>,
    ) -> Self {
        Self {
            change: LedgerChange::None,
            kind,
            outcome: InboundEmailOutcome::NeedsReview,
            order_number,
            transaction_id: None,
            detail: Some(why),
            suggested_amount,
        }
    }
}

/// Decide what `email` does to the ledger.
#[must_use]
pub fn plan(email: &AmazonEmail, input: &PlanInput<'_>) -> Plan {
    match email {
        AmazonEmail::Order {
            order_number,
            date,
            total,
        } => plan_confirmed_order(Some(order_number.as_str()), *date, *total, input),
        AmazonEmail::Shipment { order_number, .. } => Plan {
            change: LedgerChange::None,
            kind: InboundEmailKind::Shipment,
            outcome: InboundEmailOutcome::Ignored,
            order_number: order_number.clone(),
            transaction_id: None,
            detail: None,
            suggested_amount: None,
        },
        AmazonEmail::Cancellation {
            order_number,
            date,
            amount,
        } => plan_inflow(
            InboundEmailKind::Cancellation,
            order_number.as_deref(),
            *date,
            *amount,
            input,
        ),
        // Owner's rule (2026-12-09): a refund to the Amazon account balance
        // is like a gift card. It never reaches the card, and balance spent
        // later is not in an order's Grand Total, so it adds nothing.
        AmazonEmail::Refund {
            order_number,
            to_amazon_balance: true,
            ..
        } => Plan {
            change: LedgerChange::None,
            kind: InboundEmailKind::Refund,
            outcome: InboundEmailOutcome::Ignored,
            order_number: order_number.clone(),
            transaction_id: None,
            detail: Some("Refunded to the Amazon account balance, not the card.".to_owned()),
            suggested_amount: None,
        },
        AmazonEmail::Refund {
            order_number,
            date,
            amount,
            ..
        } => plan_inflow(
            InboundEmailKind::Refund,
            order_number.as_deref(),
            *date,
            *amount,
            input,
        ),
        AmazonEmail::ForwardingConfirmation { code, link } => Plan::review(
            InboundEmailKind::ForwardingConfirmation,
            None,
            confirmation_detail(code.as_deref(), link.as_deref()),
            None,
        ),
        AmazonEmail::Unreadable {
            reason,
            order_like,
            order_number,
            suggested_amount,
        } => Plan::review(
            if *order_like {
                InboundEmailKind::Order
            } else {
                InboundEmailKind::Other
            },
            order_number.clone(),
            reason.clone(),
            (*order_like).then_some(*suggested_amount).flatten(),
        ),
    }
}

/// What the owner needs to confirm Gmail forwarding: the link to open (the
/// view shows it as a link), and the code when Gmail asks for one.
fn confirmation_detail(code: Option<&str>, link: Option<&str>) -> String {
    let mut detail = "Gmail asks you to confirm forwarding to the budget address.".to_owned();
    if let Some(link) = link {
        detail.push_str(" Open this link to confirm: ");
        detail.push_str(link);
    }
    if let Some(code) = code {
        detail.push_str(" Confirmation code: ");
        detail.push_str(code);
    }
    if link.is_none() && code.is_none() {
        detail.push_str(
            " The email showed no link or code: in Gmail's forwarding settings, \
             remove the address and add it again.",
        );
    }
    detail
}

/// Plan an order charge — used for both automatic orders and manually confirmed
/// order review items so both paths share the exact same duplicate key,
/// description, settled status, and month checks.
#[must_use]
pub fn plan_confirmed_order(
    order_number: Option<&str>,
    date: NaiveDate,
    total: Money,
    input: &PlanInput<'_>,
) -> Plan {
    let order = order_number.map(str::to_owned);
    if let Some(row) = input.existing {
        return Plan {
            change: LedgerChange::None,
            kind: InboundEmailKind::Order,
            outcome: InboundEmailOutcome::AlreadyApplied,
            order_number: order,
            transaction_id: Some(row.id),
            detail: None,
            suggested_amount: None,
        };
    }
    let total = total.abs().round_to_cents();
    if !total.is_positive() {
        return Plan::review(
            InboundEmailKind::Order,
            order,
            "The order total is $0.00, so there is nothing to charge.".to_owned(),
            None,
        );
    }
    let month_id = match &input.month {
        Ok(m) => *m,
        Err(why) => {
            return Plan::review(
                InboundEmailKind::Order,
                order,
                format!("The order could not be added: {why}."),
                Some(total),
            );
        }
    };
    let (description, key) = match order_number {
        Some(n) => (format!("Amazon order {n}"), amazon_order_key(n)),
        None => (
            "Amazon order".to_owned(),
            amazon_msg_order_key(input.message_id),
        ),
    };
    let row = new_row(
        input,
        month_id,
        date,
        -total,
        description,
        key,
        TransactionStatus::Settled,
    );
    Plan {
        transaction_id: Some(row.id),
        change: LedgerChange::Create(Box::new(row)),
        kind: InboundEmailKind::Order,
        outcome: InboundEmailOutcome::Applied,
        order_number: order,
        detail: None,
        suggested_amount: None,
    }
}

fn plan_inflow(
    kind: InboundEmailKind,
    order_number: Option<&str>,
    date: NaiveDate,
    amount: Option<Money>,
    input: &PlanInput<'_>,
) -> Plan {
    let order = order_number.map(str::to_owned);
    let what = if kind == InboundEmailKind::Refund {
        "refund"
    } else {
        "cancellation"
    };
    let Some(amount) = amount.map(|a| a.abs().round_to_cents()) else {
        return Plan::review(
            kind,
            order,
            format!(
                "Amazon sent a {what} email that shows no amount, so nothing was added. \
                 Add the {what} by hand if it applies to the store card."
            ),
            None,
        );
    };
    if let Some(row) = input.existing {
        return Plan {
            change: LedgerChange::None,
            kind,
            outcome: InboundEmailOutcome::AlreadyApplied,
            order_number: order,
            transaction_id: Some(row.id),
            detail: None,
            suggested_amount: None,
        };
    }
    let month_id = match &input.month {
        Ok(m) => *m,
        Err(why) => {
            return Plan::review(
                kind,
                order,
                format!("The {what} could not be added: {why}."),
                None,
            );
        }
    };
    let description = order_number.map_or_else(
        || format!("Amazon {what}"),
        |n| format!("Amazon {what} (order {n})"),
    );
    // The order was counted as spent when placed, so money coming back is
    // counted at once too.
    let status = TransactionStatus::Settled;
    let row = new_row(
        input,
        month_id,
        date,
        amount,
        description,
        amazon_inflow_key(input.message_id),
        status,
    );
    Plan {
        transaction_id: Some(row.id),
        change: LedgerChange::Create(Box::new(row)),
        kind,
        outcome: InboundEmailOutcome::Applied,
        order_number: order,
        detail: None,
        suggested_amount: None,
    }
}

fn new_row(
    input: &PlanInput<'_>,
    month_id: MonthId,
    date: NaiveDate,
    amount: Money,
    description: String,
    key: String,
    status: TransactionStatus,
) -> Transaction {
    Transaction {
        id: TransactionId::generate(),
        user_id: input.user_id,
        month_id,
        // Never categorized here: every row waits in the triage inbox.
        category_id: None,
        account_id: input.account_id,
        date,
        amount,
        description,
        source: TransactionSource::Manual,
        plaid_transaction_id: Some(key),
        status,
        income_kind: None,
        is_rollover: false,
        is_fund_draw: false,
        is_carryover_correction: false,
        split_parent_id: None,
        held_label: None,
        local_name: None,
        matched_transaction_id: None,
        comment: None,
        is_transfer: false,
        plaid_category: None,
        created_at: input.now,
        updated_at: input.now,
    }
}

#[cfg(test)]
#[path = "amazon_email/tests.rs"]
mod tests;
