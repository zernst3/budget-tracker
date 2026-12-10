#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};

use super::*;

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, minute, 0).unwrap()
}

const FAST: RefreshTiming = RefreshTiming {
    poll_every: Duration::from_millis(1),
    give_up_after: Duration::from_millis(30),
};

/// Reports each fetch time in turn (the last one repeats), and refuses the
/// refresh when `refuse` is set.
struct Fake {
    fetches: Mutex<Vec<Option<DateTime<Utc>>>>,
    refuse: bool,
    refreshes: Mutex<usize>,
}

impl Fake {
    fn new(fetches: Vec<Option<DateTime<Utc>>>, refuse: bool) -> Self {
        Self {
            fetches: Mutex::new(fetches),
            refuse,
            refreshes: Mutex::new(0),
        }
    }
}

#[async_trait]
impl BankRefresh for Fake {
    async fn last_bank_fetch(
        &self,
        _t: &str,
        _p: RefreshProduct,
    ) -> Result<Option<DateTime<Utc>>, PlaidError> {
        let mut f = self.fetches.lock().unwrap();
        Ok(if f.len() > 1 { f.remove(0) } else { f[0] })
    }

    async fn request_refresh(&self, _t: &str, _p: RefreshProduct) -> Result<(), PlaidError> {
        *self.refreshes.lock().unwrap() += 1;
        if self.refuse {
            Err(PlaidError::Api(
                "/transactions/refresh: 400: INVALID_PRODUCT/PRODUCT_NOT_ENABLED".to_owned(),
            ))
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn a_newer_fetch_after_the_refresh_counts_as_fetched() {
    let api = Fake::new(vec![Some(at(0)), Some(at(0)), Some(at(5))], false);
    let out = refresh_from_bank(&api, "tok", RefreshProduct::Transactions, FAST).await;
    assert_eq!(out, RefreshOutcome::Fetched { at: at(5) });
    assert_eq!(*api.refreshes.lock().unwrap(), 1);
}

#[tokio::test]
async fn a_first_ever_fetch_counts_as_fetched() {
    let api = Fake::new(vec![None, Some(at(1))], false);
    assert_eq!(
        refresh_from_bank(&api, "tok", RefreshProduct::Transactions, FAST).await,
        RefreshOutcome::Fetched { at: at(1) }
    );
}

#[tokio::test]
async fn no_newer_fetch_before_the_time_limit_is_still_fetching() {
    let api = Fake::new(vec![Some(at(0))], false);
    assert_eq!(
        refresh_from_bank(&api, "tok", RefreshProduct::Transactions, FAST).await,
        RefreshOutcome::StillFetching {
            last_fetch: Some(at(0))
        }
    );
}

#[tokio::test]
async fn a_refused_refresh_reports_why_and_plaids_last_fetch() {
    let api = Fake::new(vec![Some(at(0))], true);
    match refresh_from_bank(&api, "tok", RefreshProduct::Transactions, FAST).await {
        RefreshOutcome::Refused { reason, last_fetch } => {
            assert!(reason.contains("PRODUCT_NOT_ENABLED"));
            assert_eq!(last_fetch, Some(at(0)));
        }
        other => panic!("expected Refused, got {other:?}"),
    }
}
