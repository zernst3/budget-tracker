//! Forwarded Amazon emails the app could not apply by itself
//! (`docs/AMAZON_EMAIL_INGEST.md`): listed on `/pending` until the user
//! dismisses each one. Applied emails never show here; their rows are in the
//! triage inbox like every other new transaction.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// One email waiting for the user's look.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmazonEmailReviewDto {
    /// Record id (for [`dismiss_amazon_email_review`]).
    pub id: String,
    /// When it arrived, home-zone date (`YYYY-MM-DD`).
    pub received_on: String,
    /// The email's subject.
    pub subject: String,
    /// What the app read it as (`order`, `shipment`, `cancellation`, `refund`,
    /// `forwarding confirmation`, `other`).
    pub kind: String,
    /// The Amazon order number, when one was read.
    pub order_number: Option<String>,
    /// Why it needs a look, in plain words.
    pub detail: String,
    /// For Gmail's forwarding confirmation: the Google link that confirms it
    /// (shown as a link; only Google mail hosts qualify).
    pub link: Option<String>,
}

/// The authenticated user's forwarded Amazon emails waiting for review, oldest
/// first. Empty when the Amazon email route is not configured.
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn list_amazon_email_reviews()
-> Result<Vec<AmazonEmailReviewDto>, dioxus::prelude::ServerFnError> {
    use budget_domain::inbound_email::InboundEmailKind;

    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let Some(state) = ingest_state().await else {
        return Ok(Vec::new());
    };
    let rows = state
        .inbound
        .list_open_reviews(user.id())
        .await
        .map_err(|e| server_error(&e.to_string()))?;
    Ok(rows
        .into_iter()
        .map(|r| AmazonEmailReviewDto {
            id: r.id.to_string(),
            received_on: r
                .received_at
                .with_timezone(&chrono_tz::America::New_York)
                .date_naive()
                .to_string(),
            subject: r.subject,
            kind: match r.kind {
                InboundEmailKind::Order => "order",
                InboundEmailKind::Shipment => "shipment",
                InboundEmailKind::Cancellation => "cancellation",
                InboundEmailKind::Refund => "refund",
                InboundEmailKind::ForwardingConfirmation => "forwarding confirmation",
                InboundEmailKind::Other => "other",
            }
            .to_owned(),
            order_number: r.order_number,
            link: (r.kind == InboundEmailKind::ForwardingConfirmation)
                .then(|| {
                    r.detail
                        .as_deref()
                        .and_then(budget_domain::inbound_email::google_mail_link_in)
                        .map(str::to_owned)
                })
                .flatten(),
            detail: r.detail.unwrap_or_default(),
        })
        .collect())
}

/// Mark one review item as seen; it leaves the list. The email's record stays
/// (it still blocks a re-delivery from being applied twice).
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 400 on a malformed or unknown id;
/// HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn dismiss_amazon_email_review(
    review_id: String,
) -> Result<(), dioxus::prelude::ServerFnError> {
    use budget_domain::ids::InboundEmailId;

    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let id = uuid::Uuid::parse_str(review_id.trim())
        .map(InboundEmailId::new)
        .map_err(|_| bad_request("malformed review id"))?;
    let Some(state) = ingest_state().await else {
        return Err(bad_request("review item not found"));
    };
    let Some(mut record) = state
        .inbound
        .find(user.id(), id)
        .await
        .map_err(|e| server_error(&e.to_string()))?
    else {
        return Err(bad_request("review item not found"));
    };
    if record.reviewed_at.is_none() {
        record.reviewed_at = Some(chrono::Utc::now());
        state
            .inbound
            .save(&record)
            .await
            .map_err(|e| server_error(&e.to_string()))?;
    }
    Ok(())
}

/// The ingest state, when the route is mounted.
#[cfg(feature = "server")]
async fn ingest_state() -> Option<crate::amazon_ingest::AmazonIngestState> {
    use dioxus::fullstack::FullstackContext;
    use dioxus::fullstack::axum::Extension;

    FullstackContext::extract::<Extension<crate::amazon_ingest::AmazonIngestState>, _>()
        .await
        .ok()
        .map(|Extension(state)| state)
}

#[cfg(feature = "server")]
fn bad_request(message: &str) -> dioxus::prelude::ServerFnError {
    dioxus::prelude::ServerFnError::ServerError {
        message: message.to_owned(),
        code: 400,
        details: None,
    }
}

#[cfg(feature = "server")]
fn server_error(message: &str) -> dioxus::prelude::ServerFnError {
    dioxus::prelude::ServerFnError::ServerError {
        message: message.to_owned(),
        code: 500,
        details: None,
    }
}
