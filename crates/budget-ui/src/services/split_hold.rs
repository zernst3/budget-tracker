//! Server functions for splitting one payment into parts and for held money
//! (`docs/PLAID_SYNC_DESIGN.md` §2.11), each gated by session auth
//! (`BUDGET-AUTH-GATE-1`). The rules live in
//! `budget_app_services::triage::split_hold`; these wrappers parse input, make
//! sure the current month exists (a carryover correction lands there), and map
//! errors.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use budget_domain::money::Money;

/// One held-money row, as `/portfolio` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldRowDto {
    /// Transaction id (the Undo target).
    pub id: String,
    /// ISO `YYYY-MM-DD`.
    pub date: String,
    /// Signed: positive = received and held, negative = paid back (or paid out).
    pub amount: Money,
    /// The bank description.
    pub description: String,
    /// The user's note, if any.
    pub comment: Option<String>,
}

/// One held-money balance: every row under one name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldBalanceDto {
    /// The name the user gave it, e.g. "Sublet security deposit".
    pub label: String,
    /// Positive: still held for someone else. Negative: still owed back to the
    /// user. Zero: settled.
    pub balance: Money,
    /// The rows, oldest first.
    pub rows: Vec<HeldRowDto>,
}

/// Split one posted inbox row into `parts` (signed like the row, summing to it
/// to the cent). Each part lands in the inbox to be triaged on its own; the
/// bank row stops counting. Returns the parts' ids.
///
/// # Errors
/// HTTP 401 without a session; HTTP 400 on a malformed id, an unknown row, a row
/// that is not a posted inbox row, or parts that do not add up; HTTP 500 on
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn split_transaction(
    transaction_id: String,
    parts: Vec<Money>,
) -> Result<Vec<String>, ServerFnError> {
    let (user_id, id, state, now) = prepare(&transaction_id).await?;
    let ids = state
        .triage
        .split(user_id, id, &parts, now)
        .await
        .map_err(|e| map_error(&e))?;
    Ok(ids.into_iter().map(|id| id.to_string()).collect())
}

/// Mark one posted inbox row as held money under `label`: never income, never
/// an expense, counted in that name's balance. Returning the money is held
/// under the same name.
///
/// # Errors
/// HTTP 401 without a session; HTTP 400 on a malformed id, an unknown row, a row
/// that is not a posted inbox row, or an empty / over-long name; HTTP 500 on
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn hold_transaction(
    transaction_id: String,
    label: String,
    comment: Option<String>,
) -> Result<(), ServerFnError> {
    let (user_id, id, state, now) = prepare(&transaction_id).await?;
    let comment = comment
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty());
    state
        .triage
        .hold(user_id, id, &label, comment, now)
        .await
        .map_err(|e| map_error(&e))
}

/// Undo held money (only the hold) or, for any other split row, the whole split,
/// putting the row back in the inbox.
///
/// # Errors
/// HTTP 401 without a session; HTTP 400 on a malformed id, an unknown row, or a
/// row that is neither; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn undo_split_or_hold(transaction_id: String) -> Result<(), ServerFnError> {
    let (user_id, id, state, now) = prepare(&transaction_id).await?;
    state
        .triage
        .undo_split_or_hold(user_id, id, now)
        .await
        .map_err(|e| map_error(&e))
}

/// Every held-money balance for the signed-in user, by name.
///
/// # Errors
/// HTTP 401 without a session; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn list_held_balances() -> Result<Vec<HeldBalanceDto>, ServerFnError> {
    use crate::server_state::TriageState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = TriageState::extract().await?;
    let balances = state
        .triage
        .held_balances(user.id())
        .await
        .map_err(|e| map_error(&e))?;
    Ok(balances
        .into_iter()
        .map(|b| HeldBalanceDto {
            label: b.label,
            balance: b.balance,
            rows: b
                .rows
                .into_iter()
                .map(|t| HeldRowDto {
                    id: t.id.to_string(),
                    date: t.date.to_string(),
                    amount: t.amount,
                    description: t.description,
                    comment: t.comment,
                })
                .collect(),
        })
        .collect())
}

/// Authenticate, parse the id, and make sure the current month exists (lazy,
/// idempotent, the same call triage makes) so a carryover correction has a
/// month to land in.
#[cfg(feature = "server")]
async fn prepare(
    transaction_id: &str,
) -> Result<
    (
        budget_domain::ids::UserId,
        budget_domain::ids::TransactionId,
        crate::server_state::TriageState,
        chrono::DateTime<chrono::Utc>,
    ),
    ServerFnError,
> {
    use crate::server_state::TriageState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let id = uuid::Uuid::parse_str(transaction_id.trim())
        .map(budget_domain::ids::TransactionId::new)
        .map_err(|_| bad_request("malformed transaction_id"))?;
    let state = TriageState::extract().await?;
    let now = chrono::Utc::now();
    if let Ok(month_view) = crate::server_state::MonthViewState::extract().await {
        month_view
            .lifecycle
            .ensure_current_month(user.id(), now)
            .await
            .map_err(|e| map_error(&e))?;
    }
    Ok((user.id(), id, state, now))
}

/// A rule the user broke is a 400 with the rule's own wording; anything else a
/// 500.
#[cfg(feature = "server")]
fn map_error(e: &budget_domain::DomainError) -> ServerFnError {
    use budget_domain::{DomainError, RepositoryError};
    match e {
        DomainError::Invariant(msg) | DomainError::IllegalState(msg) => bad_request(msg),
        DomainError::Repository(RepositoryError::NotFound) => bad_request("transaction not found"),
        other => ServerFnError::ServerError {
            message: other.to_string(),
            code: 500,
            details: None,
        },
    }
}

#[cfg(feature = "server")]
fn bad_request(message: &str) -> ServerFnError {
    ServerFnError::ServerError {
        message: message.to_owned(),
        code: 400,
        details: None,
    }
}
