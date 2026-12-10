//! Daily account value snapshots (`account_value_snapshots`, m0024;
//! `docs/PORTFOLIO_REVIEW_REDESIGN.md` §6, stage 2).
//!
//! The app saves each account's value once a day from the portfolio snapshot
//! it has already priced, so history costs no API call and starts the day this
//! ships. [`account_values`] turns a [`PortfolioSnapshot`] into one
//! [`AccountValue`] per account label, and labels how far each value can be
//! trusted ([`AccountValueBasis`]); nothing estimated reads as reported.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::account::Account;
use crate::error::RepositoryError;
use crate::ids::{AccountId, AccountValueSnapshotId, UserId};
use crate::money::Money;
use crate::portfolio::{PortfolioSnapshot, PriceProvenance, PricedPosition, ShareProvenance};

/// The market-data source name of a holding valued by scaling its last known
/// price by the S&P 500's move since (workplace 401(k) funds with no ticker).
/// Such a value is an estimate.
pub const SP500_PROXY_SOURCE: &str = "sp500_proxy";

/// How far a snapshot value can be trusted. Ordered: a worse basis compares
/// greater, so an account's basis is the `max` of its holdings'.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AccountValueBasis {
    /// Every figure is a market quote, the institution's own price, or an
    /// entered or synced cash balance.
    Reported,
    /// At least one holding was valued by an S&P 500 proxy, a manual price, or
    /// DRIP-estimated shares.
    Estimated,
    /// At least one holding had no price at all and is left out of the value.
    Partial,
}

impl AccountValueBasis {
    /// The stable code used on the wire and in the database enum.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Estimated => "estimated",
            Self::Partial => "partial",
        }
    }
}

/// One account's value at one moment, before it is dated and stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountValue {
    /// The account label (the key `positions` and `cash_balances` use).
    pub account_label: String,
    /// Holdings at market value plus the account's cash.
    pub value: Money,
    /// How far `value` can be trusted.
    pub basis: AccountValueBasis,
}

/// A stored daily snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountValueSnapshot {
    /// Stable identity.
    pub id: AccountValueSnapshotId,
    /// Owner.
    pub user_id: UserId,
    /// The `accounts` row the label resolves to, when one does.
    pub account_id: Option<AccountId>,
    /// The account label.
    pub account_label: String,
    /// The calendar day (home timezone) the value belongs to.
    pub snapshot_date: NaiveDate,
    /// Holdings at market value plus cash.
    pub value: Money,
    /// How far `value` can be trusted.
    pub value_basis: AccountValueBasis,
    /// When the value was observed (`ARCH-UTC-TIMESTAMPS-1`).
    pub captured_at: DateTime<Utc>,
}

/// The snapshot store (`ARCH-REPO-PER-AGGREGATE-1`).
#[async_trait::async_trait]
pub trait AccountSnapshotRepository: Send + Sync {
    /// Insert every snapshot whose `(user, label, date)` has none yet, in one
    /// statement, and leave existing ones untouched. Returns how many were
    /// inserted. Re-running it the same day inserts nothing (idempotent).
    async fn insert_missing(
        &self,
        snapshots: &[AccountValueSnapshot],
    ) -> Result<u64, RepositoryError>;

    /// Whether the user has any snapshot dated `date`.
    async fn any_on(&self, user_id: UserId, date: NaiveDate) -> Result<bool, RepositoryError>;

    /// The user's snapshots dated on or after `since`, oldest first.
    async fn list_since(
        &self,
        user_id: UserId,
        since: NaiveDate,
    ) -> Result<Vec<AccountValueSnapshot>, RepositoryError>;

    /// Every snapshot on the user's most recent snapshot day (the latest
    /// value of each account the app knew that day); empty with none.
    ///
    /// The default reads all history and is meant for test doubles; Postgres
    /// overrides it with one indexed query.
    async fn latest_day(
        &self,
        user_id: UserId,
    ) -> Result<Vec<AccountValueSnapshot>, RepositoryError> {
        let all = self.list_since(user_id, NaiveDate::MIN).await?;
        let Some(last) = all.iter().map(|s| s.snapshot_date).max() else {
            return Ok(Vec::new());
        };
        Ok(all
            .into_iter()
            .filter(|s| s.snapshot_date == last)
            .collect())
    }
}

/// The basis of one priced holding.
#[must_use]
pub fn position_basis(pp: &PricedPosition) -> AccountValueBasis {
    if pp.market_value.is_none() {
        return AccountValueBasis::Partial;
    }
    let estimated_price = match pp.quote.as_ref().map(|q| &q.provenance) {
        Some(PriceProvenance::Market { source }) => source == SP500_PROXY_SOURCE,
        Some(PriceProvenance::Manual) | None => true,
    };
    let estimated_shares = matches!(pp.share_provenance, ShareProvenance::DripEstimated { .. });
    if estimated_price || estimated_shares {
        AccountValueBasis::Estimated
    } else {
        AccountValueBasis::Reported
    }
}

/// One [`AccountValue`] per account label in `snapshot`, sorted by label:
/// the label's priced holdings plus its cash balances. An unpriced holding
/// adds nothing to the value and marks the account [`AccountValueBasis::Partial`].
///
/// An account with NO priced holding and no cash balance is left out: its
/// value is unknown, and a stored 0.00 would read as a real value later.
#[must_use]
pub fn account_values(snapshot: &PortfolioSnapshot) -> Vec<AccountValue> {
    struct Acc {
        value: Money,
        basis: AccountValueBasis,
        known: bool,
    }
    let fresh = || Acc {
        value: Money::ZERO,
        basis: AccountValueBasis::Reported,
        known: false,
    };
    let mut by_label: BTreeMap<&str, Acc> = BTreeMap::new();
    for pp in &snapshot.positions {
        let entry = by_label
            .entry(pp.position.account_label.as_str())
            .or_insert_with(fresh);
        if let Some(mv) = pp.market_value {
            entry.value += mv;
            entry.known = true;
        }
        entry.basis = entry.basis.max(position_basis(pp));
    }
    for cb in &snapshot.cash_balances {
        let entry = by_label
            .entry(cb.account_label.as_str())
            .or_insert_with(fresh);
        entry.value += cb.balance;
        entry.known = true;
    }
    by_label
        .into_iter()
        .filter(|(_, acc)| acc.known)
        .map(|(label, acc)| AccountValue {
            account_label: label.to_owned(),
            value: acc.value.round_to_cents(),
            basis: acc.basis,
        })
        .collect()
}

/// The `accounts` row an account label names, when exactly one does.
///
/// `positions` and `cash_balances` know an account only by its label, so the
/// link to `accounts` is resolved here, by one rule shared by the profile
/// editor and the daily snapshot:
///
/// 1. an account whose `name` equals the label (after trimming); else
/// 2. a label of the form `"{institution} ••••{mask}…"` (the format CSV
///    uploads and Plaid use) and an account at that institution whose mask
///    agrees ([`crate::account::masks_match`]).
///
/// More than one candidate at a step is ambiguous and resolves to nothing: an
/// unlinked account is safer than one linked to the wrong row.
#[must_use]
pub fn account_for_label<'a>(label: &str, accounts: &'a [Account]) -> Option<&'a Account> {
    let label = label.trim();
    let by_name: Vec<&Account> = accounts.iter().filter(|a| a.name.trim() == label).collect();
    match by_name.as_slice() {
        [one] => return Some(one),
        [] => {}
        _ => return None,
    }

    let (institution, rest) = label.split_once(" ••••")?;
    let label_mask = rest.split([' ', '—']).next().unwrap_or("").trim();
    if label_mask.is_empty() {
        return None;
    }
    let by_mask: Vec<&Account> = accounts
        .iter()
        .filter(|a| {
            a.institution_name
                .as_deref()
                .is_some_and(|i| i.trim().eq_ignore_ascii_case(institution.trim()))
                && a.account_mask
                    .as_deref()
                    .is_some_and(|m| crate::account::masks_match(m, label_mask))
        })
        .collect();
    match by_mask.as_slice() {
        [one] => Some(one),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
