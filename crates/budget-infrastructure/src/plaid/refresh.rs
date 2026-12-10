//! Ask Plaid to fetch from the institution before a sync.
//!
//! `/transactions/sync` and `/investments/holdings/get` return only what Plaid
//! already holds, and Plaid fetches from most institutions one to four times a
//! day. So a charge that posted ten minutes ago, or this morning's trade, would
//! not appear until Plaid's next scheduled fetch. Before each sync the app now
//! calls `/transactions/refresh` or `/investments/refresh` (Plaid fetches now),
//! then waits until `/item/get` reports a newer fetch
//! (`status.transactions.last_successful_update` or
//! `status.investments.last_successful_update`), up to a time limit. The sync
//! then runs whatever happened: a refused or unfinished refresh only means the
//! sync shows Plaid's older data, and the outcome says how old.
//!
//! Both refresh add-ons are in Plaid's Trial plan and billed per request on
//! paid plans; a plan without them refuses the call, which lands in
//! [`RefreshOutcome::Refused`].

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use budget_domain::plaid_api::PlaidError;

/// Which Plaid product to refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshProduct {
    /// Bank and card transactions (`/transactions/refresh`).
    Transactions,
    /// Brokerage holdings (`/investments/refresh`).
    Investments,
}

/// The two Plaid calls the refresh needs. Implemented by
/// [`super::HttpPlaidApi`]; faked in tests.
#[async_trait]
pub trait BankRefresh: Send + Sync {
    /// When Plaid last fetched `product` data from the institution successfully.
    ///
    /// # Errors
    /// [`PlaidError::Api`] on any Plaid or transport failure.
    async fn last_bank_fetch(
        &self,
        access_token: &str,
        product: RefreshProduct,
    ) -> Result<Option<DateTime<Utc>>, PlaidError>;

    /// Ask Plaid to fetch `product` data from the institution now.
    ///
    /// # Errors
    /// [`PlaidError::Api`] when Plaid refuses (no access to the add-on, the
    /// item needs a new login) or on a transport failure.
    async fn request_refresh(
        &self,
        access_token: &str,
        product: RefreshProduct,
    ) -> Result<(), PlaidError>;
}

/// How a pre-sync refresh went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// Plaid fetched from the bank at `at`, after the refresh was asked for.
    Fetched {
        /// Plaid's new fetch time.
        at: DateTime<Utc>,
    },
    /// Plaid accepted the refresh but had not reported a newer fetch when the
    /// wait ran out; the sync shows Plaid's data as of `last_fetch`.
    StillFetching {
        /// The latest fetch time Plaid reported, if any.
        last_fetch: Option<DateTime<Utc>>,
    },
    /// Plaid refused the refresh; the sync shows Plaid's data as of
    /// `last_fetch`.
    Refused {
        /// Plaid's refusal, already free of secrets.
        reason: String,
        /// The latest fetch time Plaid reported, if any.
        last_fetch: Option<DateTime<Utc>>,
    },
}

/// How often to ask Plaid whether the fetch is done, and when to stop waiting.
#[derive(Debug, Clone, Copy)]
pub struct RefreshTiming {
    /// Pause between `/item/get` checks.
    pub poll_every: Duration,
    /// Stop waiting after this long and sync anyway.
    pub give_up_after: Duration,
}

impl RefreshTiming {
    /// The timing the Sync button uses: Plaid documents a refresh as usually
    /// under 10 seconds and sometimes 30 or more.
    pub const SYNC_BUTTON: Self = Self {
        poll_every: Duration::from_secs(2),
        give_up_after: Duration::from_secs(30),
    };
}

/// Ask Plaid to fetch `product` from the institution, then wait (up to `timing.give_up_after`)
/// until it reports a fetch newer than the one before the request.
///
/// Never fails: every problem becomes an outcome, because the sync that
/// follows still runs on Plaid's existing data.
pub async fn refresh_from_bank(
    api: &dyn BankRefresh,
    access_token: &str,
    product: RefreshProduct,
    timing: RefreshTiming,
) -> RefreshOutcome {
    let before = api
        .last_bank_fetch(access_token, product)
        .await
        .ok()
        .flatten();
    if let Err(e) = api.request_refresh(access_token, product).await {
        return RefreshOutcome::Refused {
            reason: e.to_string(),
            last_fetch: before,
        };
    }
    let started = tokio::time::Instant::now();
    let mut latest = before;
    loop {
        if let Ok(Some(at)) = api.last_bank_fetch(access_token, product).await {
            if before.is_none_or(|b| at > b) {
                return RefreshOutcome::Fetched { at };
            }
            latest = Some(at);
        }
        if started.elapsed() >= timing.give_up_after {
            return RefreshOutcome::StillFetching { last_fetch: latest };
        }
        tokio::time::sleep(timing.poll_every).await;
    }
}

#[cfg(test)]
mod tests;
