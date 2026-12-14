//! The background half of the Amazon email route: claim a saved email, read
//! it, change the ledger, mark it done (`docs/AMAZON_EMAIL_INGEST.md`).
//!
//! Each saved email gets one detached task ([`spawn_read`]) that is NOT tied to
//! the request that saved it, so Mailgun hanging up cannot cancel a read. The
//! task claims the row (one atomic UPDATE, so a second task or replica gets
//! nothing), reads it, applies it, and finishes it. A transient failure puts
//! the row back as `received` with a `next_attempt_at` and the same task sleeps
//! until then, in memory. Nothing polls the database: with no email pending the
//! app makes no query for this feature. A restart loses the sleeping tasks, so
//! one query at boot ([`resume_unfinished`]) schedules every row not done.
//!
//! After [`GIVE_UP_AFTER`] since the email was received, a read, a ledger save
//! or a finish that still fails becomes a review item on `/pending` (naming the
//! error), so nothing is lost and nothing retries forever. If even that review
//! item cannot be written, the task stops and logs an error; the next startup
//! sweep tries the row once more.

use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Utc};

use budget_app_services::amazon_email::{LedgerChange, PlanInput, lookup_for, plan};
use budget_domain::ids::InboundEmailId;
use budget_domain::inbound_email::{
    AmazonEmail, ClaimedEmail, EmailFinish, InboundEmailKind, InboundEmailOutcome,
    InboundEmailStatus, UnfinishedEmail,
};
use budget_infrastructure::advisor::amazon_email::EmailToRead;

use super::AmazonIngestState;

/// How long a claim lasts. A worker that dies mid-read frees its row after
/// this (the next sweep or retry can claim it).
pub const CLAIM_LEASE: Duration = Duration::minutes(5);

/// The longest one read may take (inside [`CLAIM_LEASE`], so the claim cannot
/// expire under a live read). The reader's own retries are capped at 90 s.
pub const READ_TIMEOUT: StdDuration = StdDuration::from_secs(150);

/// After this long since receipt, a read that keeps failing is kept as a
/// review item instead of being retried again.
pub const GIVE_UP_AFTER: Duration = Duration::hours(6);

/// Minutes to wait after the 1st, 2nd, ... failed attempt; then hourly.
const BACKOFF_MINUTES: [i64; 5] = [1, 2, 5, 10, 30];

/// How long to wait before the next attempt, after `attempts` claims so far.
#[must_use]
pub fn retry_delay(attempts: i32) -> Duration {
    let index = usize::try_from(attempts.saturating_sub(1)).unwrap_or(0);
    Duration::minutes(BACKOFF_MINUTES.get(index).copied().unwrap_or(60))
}

/// What one pass over a saved email ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The row is done.
    Finished,
    /// Nothing to do: another worker holds it, or it is already done.
    Skipped,
    /// A transient failure: try again at this time.
    RetryAt(DateTime<Utc>),
    /// Past the give-up time and even the review item could not be written:
    /// stop retrying (an error was logged).
    Abandoned,
}

/// Start the detached task that reads email `id`, at once (`run_at: None`) or
/// at `run_at`. Nothing waits for it: it ends on its own.
pub fn spawn_read(state: AmazonIngestState, id: InboundEmailId, run_at: Option<DateTime<Utc>>) {
    tokio::spawn(run_until_settled(state, id, run_at));
}

/// Run [`process_once`] until the row is finished or skipped, sleeping in
/// memory between attempts.
pub async fn run_until_settled(
    state: AmazonIngestState,
    id: InboundEmailId,
    mut run_at: Option<DateTime<Utc>>,
) {
    loop {
        if let Some(at) = run_at {
            let wait = (at - (state.now)()).to_std().unwrap_or_default();
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        match process_once(&state, id).await {
            Step::Finished | Step::Skipped | Step::Abandoned => return,
            Step::RetryAt(at) => run_at = Some(at),
        }
    }
}

/// One pass: claim, read, apply, finish (or release for a later retry).
pub async fn process_once(state: &AmazonIngestState, id: InboundEmailId) -> Step {
    let now = (state.now)();
    let claimed = match state.inbound.claim(id, now, CLAIM_LEASE).await {
        Ok(Some(claimed)) => claimed,
        Ok(None) => return Step::Skipped,
        Err(e) => {
            // The row is untouched (still `received`); try again soon.
            tracing::error!("amazon ingest: claiming {id} failed: {e}");
            return Step::RetryAt(now + retry_delay(1));
        }
    };

    let to_read = EmailToRead {
        subject: &claimed.subject,
        from_address: &claimed.from_address,
        text: &claimed.email_text,
        date: claimed.email_date,
    };
    let read = tokio::time::timeout(READ_TIMEOUT, state.reader.read(&to_read))
        .await
        .unwrap_or_else(|_| Err("the reader did not answer in time".to_owned()));
    let now = (state.now)();
    let email = match read {
        Ok(email) => email,
        Err(why) if now - claimed.received_at < GIVE_UP_AFTER => {
            tracing::warn!("amazon ingest: could not read {id} yet, will retry: {why}");
            return release(state, &claimed, now, &why).await;
        }
        Err(why) => AmazonEmail::unreadable(format!(
            "\"{}\" could not be read after hours of retries ({why}). Check it in your \
             mail and add it by hand if needed.",
            claimed.subject
        )),
    };

    let finish = match apply(state, &claimed, &email, now).await {
        Ok(finish) => finish,
        Err(why) => {
            tracing::error!("amazon ingest: saving {id} failed: {why}");
            return retry_or_give_up(state, &claimed, now, "could not be saved", &why).await;
        }
    };
    match state.inbound.finish(id, &finish).await {
        Ok(()) => Step::Finished,
        Err(e) => {
            // The ledger row may already exist. The retry finds it by its key
            // and records `already_applied`, never a second row.
            tracing::error!("amazon ingest: finishing {id} failed: {e}");
            retry_or_give_up(
                state,
                &claimed,
                now,
                "could not be recorded",
                &e.to_string(),
            )
            .await
        }
    }
}

/// A save or finish failed. Within [`GIVE_UP_AFTER`] of receipt, release the
/// claim for a retry; past it, finish the row as a review item that names the
/// error instead (a permanent error would otherwise retry hourly forever and
/// keep the database awake). If that finish fails too, stop and log.
async fn retry_or_give_up(
    state: &AmazonIngestState,
    claimed: &ClaimedEmail,
    now: DateTime<Utc>,
    what: &str,
    why: &str,
) -> Step {
    if now - claimed.received_at < GIVE_UP_AFTER {
        return release(state, claimed, now, why).await;
    }
    let review = EmailFinish {
        kind: InboundEmailKind::Other,
        outcome: InboundEmailOutcome::NeedsReview,
        order_number: None,
        transaction_id: None,
        detail: Some(format!(
            "\"{}\" {what} after hours of retries ({why}). Check it in your mail and add it by \
             hand if needed.",
            claimed.subject
        )),
        suggested_amount: None,
    };
    match state.inbound.finish(claimed.id, &review).await {
        Ok(()) => {
            tracing::error!(
                "amazon ingest: gave up on {} after {} h; kept as a review item",
                claimed.id,
                GIVE_UP_AFTER.num_hours()
            );
            Step::Finished
        }
        Err(e) => {
            tracing::error!(
                "amazon ingest: gave up on {} but could not record the review item, \
                 no more retries: {e}",
                claimed.id
            );
            Step::Abandoned
        }
    }
}

/// Put a claimed row back as `received`, due after the back-off.
async fn release(
    state: &AmazonIngestState,
    claimed: &ClaimedEmail,
    now: DateTime<Utc>,
    why: &str,
) -> Step {
    let at = now + retry_delay(claimed.attempts);
    match state.inbound.release_for_retry(claimed.id, at, why).await {
        Ok(()) => Step::RetryAt(at),
        Err(e) => {
            // Still `reading`: its claim lapses after the lease, so ask again then.
            tracing::error!("amazon ingest: releasing {} failed: {e}", claimed.id);
            Step::RetryAt(now + CLAIM_LEASE + Duration::seconds(1))
        }
    }
}

/// Plan the email's ledger change and write it. Safe to run twice for one
/// email: the second run finds the row by its key and plans `already_applied`.
async fn apply(
    state: &AmazonIngestState,
    claimed: &ClaimedEmail,
    email: &AmazonEmail,
    now: DateTime<Utc>,
) -> Result<EmailFinish, String> {
    let lookup = lookup_for(email, &claimed.message_id);
    let existing = match &lookup {
        Some(l) => state.ledger.find_by_key(state.user_id, &l.key).await?,
        None => None,
    };
    let month = match lookup.as_ref().map(|l| l.new_row_date) {
        Some(date) if existing.is_none() => {
            state
                .ledger
                .open_month_for(state.user_id, date, state.tracking_start_date)
                .await
        }
        _ => Err("no new row".to_owned()),
    };
    let planned = plan(
        email,
        &PlanInput {
            user_id: state.user_id,
            account_id: state.account_id,
            message_id: &claimed.message_id,
            existing: existing.as_ref(),
            month,
            now,
        },
    );
    match &planned.change {
        LedgerChange::Create(row) => state.ledger.save_row(row.as_ref()).await?,
        LedgerChange::None => {}
    }
    Ok(EmailFinish {
        kind: planned.kind,
        outcome: planned.outcome,
        order_number: planned.order_number,
        transaction_id: planned.transaction_id,
        detail: planned.detail,
        suggested_amount: planned.suggested_amount,
    })
}

/// Startup sweep: ONE query for every row not done, each scheduled as a
/// detached task. A `received` row runs when due; a `reading` row (its worker
/// died with the old process) runs when its claim lapses. Returns how many.
///
/// # Errors
/// The repository error when the one query fails.
pub async fn resume_unfinished(
    state: &AmazonIngestState,
) -> Result<usize, budget_domain::RepositoryError> {
    let rows = state.inbound.list_unfinished().await?;
    let count = rows.len();
    for UnfinishedEmail {
        id,
        status,
        next_attempt_at,
        claimed_until,
    } in rows
    {
        let run_at = match status {
            // A claim is free only once it has strictly expired, so ask a
            // moment after it lapses (waking exactly at expiry would find the
            // row still held and give up).
            InboundEmailStatus::Reading => claimed_until.map(|until| until + Duration::seconds(1)),
            InboundEmailStatus::Received | InboundEmailStatus::Done => next_attempt_at,
        };
        spawn_read(state.clone(), id, run_at);
    }
    Ok(count)
}

/// Run [`resume_unfinished`] once the app is up, trying a few more times if the
/// database is not answering yet (it may be waking). Never loops forever and
/// never runs on a timer.
pub fn spawn_startup_sweep(state: AmazonIngestState) {
    tokio::spawn(async move {
        for wait_secs in [0_u64, 30, 60, 120, 300] {
            tokio::time::sleep(StdDuration::from_secs(wait_secs)).await;
            match resume_unfinished(&state).await {
                Ok(0) => return,
                Ok(n) => {
                    tracing::info!("amazon ingest: resumed {n} unfinished email(s)");
                    return;
                }
                Err(e) => tracing::error!("amazon ingest: startup sweep failed: {e}"),
            }
        }
    });
}
