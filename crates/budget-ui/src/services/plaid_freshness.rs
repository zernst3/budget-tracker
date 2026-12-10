//! The pre-sync refresh for every configured Plaid connection, run in
//! parallel, and the plain note each one gets in the sync message.
//!
//! Server-only: it runs inside `sync_plaid_vault_accounts`.

use chrono::{DateTime, Utc};

use budget_infrastructure::plaid::{
    BankRefresh, RefreshOutcome, RefreshProduct, RefreshTiming, refresh_from_bank,
};

use super::plaid_vault_sync::{PlaidTokenProduct, PlaidTokenRef, display_institution_name};

/// One connection's refresh, by its token reference.
pub struct Freshness {
    /// The institution's display name ("Bank of America").
    pub institution: String,
    /// How the refresh went.
    pub outcome: RefreshOutcome,
}

/// Ask Plaid to fetch from every connection in `refs` at once, each with its
/// own access token, and wait for them together (`SPIRIT-OPTIMIZE-1`: four
/// connections take about as long as one). A token that cannot be read is
/// skipped here; the sync reports it.
pub async fn refresh_all(
    api: &dyn BankRefresh,
    refs: &[(&PlaidTokenRef, String)],
    timing: RefreshTiming,
) -> Vec<Freshness> {
    let futs = refs.iter().map(|(r, token)| async move {
        let product = match r.product {
            PlaidTokenProduct::Transactions => RefreshProduct::Transactions,
            PlaidTokenProduct::Investments => RefreshProduct::Investments,
        };
        Freshness {
            institution: display_institution_name(&r.institution_slug),
            outcome: refresh_from_bank(api, token, product, timing).await,
        }
    });
    futures::future::join_all(futs).await
}

fn home_time(at: DateTime<Utc>) -> String {
    at.with_timezone(&chrono_tz::America::New_York)
        .format("%b %-d, %-I:%M %p")
        .to_string()
}

fn as_of(last: Option<DateTime<Utc>>) -> String {
    last.map_or_else(
        || "Plaid has not said when it last checked".to_owned(),
        |at| format!("Plaid last checked {}", home_time(at)),
    )
}

/// The note for one connection: whether Plaid checked the institution just
/// now, and if not, how old the synced data is.
#[must_use]
pub fn freshness_note(f: &Freshness) -> String {
    let inst = &f.institution;
    match &f.outcome {
        RefreshOutcome::Fetched { at } => {
            format!(
                "{inst}: Plaid checked for new data just now ({})",
                home_time(*at)
            )
        }
        RefreshOutcome::StillFetching { last_fetch } => format!(
            "{inst}: Plaid was still checking after 30 seconds, so this sync shows \
             older data ({}). Sync again in a minute",
            as_of(*last_fetch)
        ),
        RefreshOutcome::Refused { reason, last_fetch } => format!(
            "{inst}: Plaid would not check now ({reason}), so this sync shows \
             older data ({})",
            as_of(*last_fetch)
        ),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use chrono::TimeZone;

    use super::*;

    fn f(outcome: RefreshOutcome) -> Freshness {
        Freshness {
            institution: "Demo Bank".to_owned(),
            outcome,
        }
    }

    #[test]
    fn each_outcome_says_how_fresh_the_data_is() {
        let at = Utc.with_ymd_and_hms(2026, 12, 10, 0, 2, 0).unwrap();
        assert_eq!(
            freshness_note(&f(RefreshOutcome::Fetched { at })),
            "Demo Bank: Plaid checked for new data just now (Dec 9, 7:02 PM)"
        );
        let slow = freshness_note(&f(RefreshOutcome::StillFetching {
            last_fetch: Some(at),
        }));
        assert!(slow.contains("Plaid last checked Dec 9, 7:02 PM"));
        assert!(slow.contains("Sync again in a minute"));
        let refused = freshness_note(&f(RefreshOutcome::Refused {
            reason: "PRODUCT_NOT_ENABLED".to_owned(),
            last_fetch: None,
        }));
        assert!(refused.contains("(PRODUCT_NOT_ENABLED)"));
        assert!(refused.contains("Plaid has not said when it last checked"));
    }
}
