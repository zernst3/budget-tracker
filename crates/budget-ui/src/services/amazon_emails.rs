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

/// One forwarded email that is saved but not read yet. Carries no email text
/// and no address: the page shows one read-only line from these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmazonEmailWaitingDto {
    /// Record id.
    pub id: String,
    /// The email's subject.
    pub subject: String,
    /// `received` or `reading`.
    pub status: String,
    /// Read attempts so far.
    pub attempts: i32,
    /// For an email waiting to retry: when the next try is due, `HH:MM` in the
    /// home time zone (ET).
    pub next_try_et: Option<String>,
}

/// Whether the email failed an attempt and is waiting to be read again. The
/// first attempt (`reading` with one attempt) is not a retry.
fn is_retrying(item: &AmazonEmailWaitingDto) -> bool {
    item.attempts > 0 && !(item.status == "reading" && item.attempts == 1)
}

/// The one line `/pending` shows for emails saved but not read yet, or `None`
/// when there are none. One email: its subject. Several: the count. A retrying
/// email adds the (soonest) next-try time.
#[must_use]
pub fn waiting_line(items: &[AmazonEmailWaitingDto]) -> Option<String> {
    use std::fmt::Write as _;

    let mut line = match items {
        [] => return None,
        [one] => format!(
            "1 Amazon email received, waiting to be read: \"{}\"",
            one.subject
        ),
        many => format!("{} Amazon emails received, waiting to be read", many.len()),
    };
    let retrying: Vec<&AmazonEmailWaitingDto> = items.iter().filter(|i| is_retrying(i)).collect();
    if !retrying.is_empty() {
        // `HH:MM` strings sort as times within a day; the soonest is shown.
        match retrying
            .iter()
            .filter_map(|i| i.next_try_et.as_deref())
            .min()
        {
            Some(time) => {
                let _ = write!(line, " (retrying, next try ~{time} ET)");
            }
            None => line.push_str(" (retrying)"),
        }
    }
    Some(line)
}

/// The summaries as DTOs: only emails not done, with the next try in ET.
#[cfg(feature = "server")]
#[must_use]
pub fn waiting_dtos(
    rows: Vec<budget_domain::inbound_email::UnreadEmailSummary>,
) -> Vec<AmazonEmailWaitingDto> {
    use budget_domain::inbound_email::InboundEmailStatus;

    rows.into_iter()
        .filter_map(|r| {
            let status = match r.status {
                InboundEmailStatus::Received => "received",
                InboundEmailStatus::Reading => "reading",
                InboundEmailStatus::Done => return None,
            };
            Some(AmazonEmailWaitingDto {
                id: r.id.to_string(),
                subject: r.subject,
                status: status.to_owned(),
                attempts: r.attempts,
                next_try_et: r.next_attempt_at.map(|t| {
                    t.with_timezone(&chrono_tz::America::New_York)
                        .format("%H:%M")
                        .to_string()
                }),
            })
        })
        .collect()
}

/// The authenticated user's forwarded Amazon emails saved but not read yet,
/// oldest first. One light query when the page loads (never on a timer).
/// Empty when the Amazon email route is not configured.
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn list_amazon_emails_waiting()
-> Result<Vec<AmazonEmailWaitingDto>, dioxus::prelude::ServerFnError> {
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let Some(state) = ingest_state().await else {
        return Ok(Vec::new());
    };
    let rows = state
        .inbound
        .list_unread(user.id())
        .await
        .map_err(|e| server_error(&e.to_string()))?;
    Ok(waiting_dtos(rows))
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
    let Some(record) = state
        .inbound
        .find(user.id(), id)
        .await
        .map_err(|e| server_error(&e.to_string()))?
    else {
        return Err(bad_request("review item not found"));
    };
    if record.reviewed_at.is_none() {
        state
            .inbound
            .mark_reviewed(user.id(), id, chrono::Utc::now())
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

#[cfg(all(test, feature = "server"))]
mod tests {
    #![allow(clippy::unwrap_used)]

    use chrono::{TimeZone, Utc};

    use budget_domain::ids::InboundEmailId;
    use budget_domain::inbound_email::{InboundEmailStatus, UnreadEmailSummary};

    use super::*;

    fn summary(
        subject: &str,
        status: InboundEmailStatus,
        attempts: i32,
        next: Option<chrono::DateTime<Utc>>,
    ) -> UnreadEmailSummary {
        UnreadEmailSummary {
            id: InboundEmailId::generate(),
            subject: subject.to_owned(),
            status,
            attempts,
            next_attempt_at: next,
        }
    }

    fn line(rows: Vec<UnreadEmailSummary>) -> Option<String> {
        waiting_line(&waiting_dtos(rows))
    }

    #[test]
    fn nothing_waiting_shows_no_line() {
        assert_eq!(line(vec![]), None);
        // A done row is never shown, even if one reached the mapper.
        assert_eq!(
            line(vec![summary(
                "Old order",
                InboundEmailStatus::Done,
                1,
                None
            )]),
            None
        );
    }

    #[test]
    fn one_received_email_shows_its_subject() {
        let rows = vec![summary(
            "Your Amazon.com order",
            InboundEmailStatus::Received,
            0,
            None,
        )];
        assert_eq!(
            line(rows).unwrap(),
            "1 Amazon email received, waiting to be read: \"Your Amazon.com order\""
        );
    }

    #[test]
    fn the_first_read_in_progress_is_not_a_retry() {
        let rows = vec![summary(
            "Ordered: a thing",
            InboundEmailStatus::Reading,
            1,
            None,
        )];
        assert_eq!(
            line(rows).unwrap(),
            "1 Amazon email received, waiting to be read: \"Ordered: a thing\""
        );
    }

    #[test]
    fn a_retrying_email_shows_the_next_try_in_eastern_time() {
        // 2026-12-14 19:45 UTC is 14:45 EST.
        let next = Utc.with_ymd_and_hms(2026, 12, 14, 19, 45, 0).unwrap();
        let rows = vec![summary(
            "Ordered: a thing",
            InboundEmailStatus::Received,
            2,
            Some(next),
        )];
        assert_eq!(
            line(rows).unwrap(),
            "1 Amazon email received, waiting to be read: \"Ordered: a thing\" \
             (retrying, next try ~14:45 ET)"
        );
    }

    #[test]
    fn a_retry_in_progress_has_no_time() {
        let rows = vec![summary(
            "Ordered: a thing",
            InboundEmailStatus::Reading,
            2,
            None,
        )];
        assert!(line(rows).unwrap().ends_with("(retrying)"));
    }

    #[test]
    fn several_emails_show_the_count_and_the_soonest_retry() {
        let early = Utc.with_ymd_and_hms(2026, 12, 14, 19, 5, 0).unwrap();
        let late = Utc.with_ymd_and_hms(2026, 12, 14, 20, 30, 0).unwrap();
        let rows = vec![
            summary("A", InboundEmailStatus::Received, 3, Some(late)),
            summary("B", InboundEmailStatus::Received, 1, Some(early)),
            summary("C", InboundEmailStatus::Received, 0, None),
        ];
        assert_eq!(
            line(rows).unwrap(),
            "3 Amazon emails received, waiting to be read (retrying, next try ~14:05 ET)"
        );
    }

    /// Nothing but the five summary fields goes to the browser: no email text,
    /// no address, no token.
    #[test]
    fn the_waiting_dto_has_no_body_fields() {
        let dto = waiting_dtos(vec![summary("S", InboundEmailStatus::Received, 0, None)]).remove(0);
        let json = serde_json::to_value(&dto).unwrap();
        let mut keys: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["attempts", "id", "next_try_et", "status", "subject"]);
    }
}
