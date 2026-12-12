//! Portfolio grounding-snapshot assembly (`docs/AI_FEATURE_DESIGN.md §Phase 3`).
//!
//! The single home for turning a user's [`Position`]s + [`CashBalance`]s + the
//! [`MarketDataProvider`] port into a [`PortfolioSnapshot`] — the locked, citable
//! ground-truth surface the advisor reasons over and `reconcile` checks against.
//! Both the Phase-3 `portfolio_snapshot` server function and the Phase-5
//! `GeneratePortfolioReview` use-case assemble through this one function so the
//! snapshot shape cannot drift between "what the UI shows" and "what reconcile
//! grounds against."
//!
//! ## Concurrency (`ARCH-PARALLEL-INDEPENDENT-1`)
//!
//! Per-ticker `market.quote(..)` calls are independent, so they run
//! concurrently: once per distinct ticker, at most [`QUOTE_CONCURRENCY`] at a
//! time. A provider error on ANY ticker fails the
//! whole assembly (it is a transport failure, not a per-ticker degrade); a
//! provider that wants a ticker to degrade returns `Ok(None)` instead.
//!
//! ## Manual-price fallback (resolution of a design/locked-type tension)
//!
//! `§Phase 3` describes "a `None`/failed quote falls back to a manual price if
//! the position has one." The locked [`Position`] shape carries no per-position
//! manual *price* field (only `cost_basis`), so in v1 the "manual fallback" is
//! realized by the [`MarketDataProvider`] itself returning a quote tagged
//! [`PriceProvenance::Manual`] — the assembly consumes whatever provenance the
//! provider yields and degrades to `quote: None` only when the provider returns
//! `Ok(None)`. (If a dedicated per-position manual-price field is added later, it
//! slots in here as the fallback before the degrade; the snapshot shape does not
//! change.)
//!
//! ## Money (`BUDGET-MONEY-1`)
//!
//! `market_value = round_to_cents(shares * price)`; `shares` is a `Decimal`
//! COUNT (never `Money`), the price is `Money`. Every sum is exact `Money`
//! arithmetic; no `f64` appears.

use chrono::{DateTime, Utc};
use futures::future::try_join_all;

use budget_domain::ids::UserId;
use budget_domain::money::Money;
use std::collections::HashMap;

use budget_domain::portfolio::{
    CashBalance, MarketDataError, MarketDataProvider, NetWorth, PortfolioSnapshot, Position,
    PriceQuote, PricedPosition, ShareProvenance, Ticker,
};

use crate::error::ServiceError;
use crate::portfolio_drip::DripCatchUpService;

/// How many quote requests run at once. The default provider is Finnhub
/// (60 calls a minute on the free plan, per its docs), shared with the review's
/// news calls, so a snapshot asks a few at a time.
pub const QUOTE_CONCURRENCY: usize = 4;

/// Resolve quotes for `positions` concurrently and assemble the grounding
/// [`PortfolioSnapshot`] (`ARCH-PARALLEL-INDEPENDENT-1`).
///
/// `now` stamps `captured_at`. A provider error on any ticker propagates (a
/// transport failure); a per-ticker degrade is the provider returning `Ok(None)`.
///
/// # Errors
/// [`MarketDataError`] if the market provider errors on any ticker.
pub async fn assemble_snapshot(
    user_id: UserId,
    positions: Vec<Position>,
    cash_balances: Vec<CashBalance>,
    market: &dyn MarketDataProvider,
    now: DateTime<Utc>,
) -> Result<PortfolioSnapshot, MarketDataError> {
    // One quote per distinct ticker, a few at a time, then price every position.
    let quotes = quote_distinct(market, positions.iter().map(|p| &p.ticker)).await?;
    let priced = positions
        .into_iter()
        .map(|position| {
            let quote = quotes.get(&position.ticker).cloned().flatten();
            price_position(position, quote)
        })
        .collect();

    // v1 net worth is assets-only (`§Open Items 3` resolved): liabilities = ZERO,
    // a reserved flag, not an assumption — handled in `assemble_from_priced`.
    Ok(assemble_from_priced(user_id, priced, cash_balances, now))
}

/// Assemble the grounding snapshot, FIRST lazily applying any new DRIP
/// dividends per position via the idempotent catch-up engine, then pricing the
/// estimated current shares (`docs/DRIP_REALTIME_DESIGN.md §6`, P7.4 wire-in).
///
/// For each position: run [`DripCatchUpService::catch_up_position`] (apply every
/// unprocessed `(position, pay-date)` exactly once, in date order, under the
/// `(position_id, pay_date)` unique guard — `BUDGET-IDEMPOTENT-MONTH-INIT-1`),
/// then replace the position's `shares` with the engine's estimated CURRENT count
/// (`baseline + Σ accretion`, `BUDGET-ROLLOVER-INTEGRITY-1`) and carry its
/// [`ShareProvenance`] label onto the [`PricedPosition`] so nothing estimated
/// renders as confirmed (`BUDGET-AI-1`, §2.5/§8). Catch-up runs concurrently per
/// position (`ARCH-PARALLEL-INDEPENDENT-1`); the quote fan-out then proceeds
/// exactly as [`assemble_snapshot`].
///
/// Opening the app thus lazily reconciles DRIP once per new dividend; a same-day
/// re-open is a no-op (the catch-up engine is re-entrant). Re-baselining on upload
/// (the per-account upsert, §6) restores `Uploaded` provenance.
///
/// # Errors
/// [`ServiceError`] if the catch-up engine errors on any position; a market
/// provider error on any ticker propagates (wrapped) the same as
/// [`assemble_snapshot`].
pub async fn assemble_snapshot_with_drip(
    user_id: UserId,
    positions: Vec<Position>,
    cash_balances: Vec<CashBalance>,
    market: &dyn MarketDataProvider,
    drip: &DripCatchUpService,
    now: DateTime<Utc>,
) -> Result<PortfolioSnapshot, ServiceError> {
    // 1. Lazy DRIP catch-up per position (idempotent, re-entrant). Independent per
    // position, so fan out concurrently (`ARCH-PARALLEL-INDEPENDENT-1`). Each
    // future returns the position with its `shares` replaced by the estimated
    // CURRENT count, plus the provenance label.
    let estimated: Vec<(Position, ShareProvenance)> =
        try_join_all(positions.into_iter().map(|position| async move {
            let result = drip.catch_up_position(&position).await?;
            let estimated_position = Position {
                shares: result.current_shares,
                ..position
            };
            Ok::<_, ServiceError>((estimated_position, result.provenance))
        }))
        .await?;

    // 2. Concurrent quote fan-out over the estimated positions, carrying each
    // position's provenance onto the priced row.
    let quotes = quote_distinct(market, estimated.iter().map(|(p, _)| &p.ticker))
        .await
        .map_err(|e| ServiceError::AdvisorTransport(e.to_string()))?;
    let priced = estimated
        .into_iter()
        .map(|(position, provenance)| {
            let quote = quotes.get(&position.ticker).cloned().flatten();
            price_position_with_provenance(position, quote, provenance)
        })
        .collect();

    Ok(assemble_from_priced(user_id, priced, cash_balances, now))
}

/// Quote each DISTINCT ticker once, at most [`QUOTE_CONCURRENCY`] at a time
/// (`SPIRIT-OPTIMIZE-1`: no N+1). A ticker held in several accounts used to be
/// fetched once per position, all at once, which ran Finnhub past its rate
/// limit (prod 2026-12-11). A provider error on any ticker fails the whole
/// assembly, as before.
async fn quote_distinct<'a>(
    market: &dyn MarketDataProvider,
    tickers: impl Iterator<Item = &'a Ticker>,
) -> Result<HashMap<Ticker, Option<PriceQuote>>, MarketDataError> {
    use futures::{StreamExt as _, TryStreamExt as _};

    let mut distinct: Vec<Ticker> = Vec::new();
    for t in tickers {
        if !distinct.contains(t) {
            distinct.push(t.clone());
        }
    }
    futures::stream::iter(distinct)
        .map(|ticker| async move {
            let quote = market.quote(&ticker).await?;
            Ok::<_, MarketDataError>((ticker, quote))
        })
        .buffer_unordered(QUOTE_CONCURRENCY)
        .try_collect()
        .await
}

/// Build the aggregate [`PortfolioSnapshot`] from already-priced positions +
/// balances (the shared tail of both assembly paths).
#[must_use]
fn assemble_from_priced(
    user_id: UserId,
    priced: Vec<PricedPosition>,
    cash_balances: Vec<CashBalance>,
    now: DateTime<Utc>,
) -> PortfolioSnapshot {
    let buffer_total = sum_reserved(&cash_balances);
    let total_cash = sum_all(&cash_balances);
    let total_invested = sum_market_values(&priced);
    let liabilities = Money::ZERO;
    let total = total_cash + total_invested - liabilities;

    PortfolioSnapshot {
        user_id,
        positions: priced,
        cash_balances,
        buffer_total,
        net_worth: NetWorth {
            total_cash,
            total_positions: total_invested,
            liabilities,
            total,
        },
        total_invested,
        captured_at: now,
        market_news: Vec::new(),
        goals: None,
        review_kind: budget_domain::portfolio::ReviewKind::Recommendations,
        news: Vec::new(),
    }
}

/// Build a [`PricedPosition`] from a position and its resolved quote.
///
/// `market_value` is `Some(round_to_cents(shares * price))` exactly when a quote
/// is present, and `None` otherwise (the `None`-iff-`None` invariant the snapshot
/// type documents).
#[must_use]
pub fn price_position(position: Position, quote: Option<PriceQuote>) -> PricedPosition {
    // Phase 7 catch-up has not run here: the share count is the confirmed
    // baseline, so provenance is `Uploaded`. The DRIP wire-in (P7.4) replaces this
    // with `price_position_with_provenance` carrying the accreted shares + label.
    price_position_with_provenance(position, quote, ShareProvenance::Uploaded)
}

/// Build a [`PricedPosition`] from a position, its resolved quote, and an explicit
/// [`ShareProvenance`] label (Phase 7).
///
/// `effective_shares` for the market value comes from the position's `shares`
/// field, which the DRIP catch-up engine has already replaced with the estimated
/// current count (baseline + accretion) before assembly when DRIP is active; the
/// `provenance` carries the label so the UI / AI review present the estimate
/// honestly (`BUDGET-AI-1`).
#[must_use]
pub fn price_position_with_provenance(
    position: Position,
    quote: Option<PriceQuote>,
    provenance: ShareProvenance,
) -> PricedPosition {
    let market_value = quote
        .as_ref()
        .map(|q| Money::from_decimal(position.shares * q.price.as_decimal()).round_to_cents());
    PricedPosition {
        position,
        quote,
        market_value,
        share_provenance: provenance,
    }
}

/// Sum the reserved cash balances (the non-investable buffer).
#[must_use]
fn sum_reserved(balances: &[CashBalance]) -> Money {
    balances
        .iter()
        .filter(|b| b.reserved)
        .map(|b| b.balance)
        .sum()
}

/// Sum all cash balances (reserved and unreserved).
#[must_use]
fn sum_all(balances: &[CashBalance]) -> Money {
    balances.iter().map(|b| b.balance).sum()
}

/// Sum the resolved market values, skipping unresolved (`None`) positions.
#[must_use]
fn sum_market_values(priced: &[PricedPosition]) -> Money {
    priced.iter().filter_map(|p| p.market_value).sum()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use async_trait::async_trait;
    use budget_domain::enums::AccountType;
    use budget_domain::ids::PositionId;
    use budget_domain::portfolio::{PriceProvenance, Ticker};
    use rust_decimal::Decimal;
    use std::collections::HashMap;

    /// A tiny in-test market provider keyed by ticker string.
    struct FakeMarket {
        quotes: HashMap<String, Option<PriceQuote>>,
        error_on: Option<String>,
    }

    #[async_trait]
    impl MarketDataProvider for FakeMarket {
        async fn quote(&self, ticker: &Ticker) -> Result<Option<PriceQuote>, MarketDataError> {
            if self.error_on.as_deref() == Some(ticker.as_str()) {
                return Err(MarketDataError::Api("boom".to_owned()));
            }
            Ok(self.quotes.get(ticker.as_str()).cloned().flatten())
        }
    }

    fn position(ticker: &str, shares: i64) -> Position {
        let now = Utc::now();
        Position {
            id: PositionId::generate(),
            user_id: UserId::generate(),
            ticker: Ticker::try_new(ticker).unwrap(),
            account_label: "Brokerage".to_owned(),
            account_type: AccountType::Investment,
            shares: Decimal::new(shares, 0),
            cost_basis: None,
            drip_enabled: false,
            baseline_as_of: now,
            created_at: now,
            updated_at: now,
        }
    }

    fn quote(price_cents: i64, provenance: PriceProvenance) -> PriceQuote {
        PriceQuote {
            price: Money::from_minor(price_cents),
            provenance,
            as_of: Utc::now(),
            daily_change: None,
            daily_change_pct: None,
        }
    }

    fn balance(label: &str, cents: i64, reserved: bool) -> CashBalance {
        CashBalance {
            account_label: label.to_owned(),
            balance: Money::from_minor(cents),
            reserved,
        }
    }

    #[tokio::test]
    async fn assembles_totals_skipping_unresolved_positions() {
        // AAPL $180 x 10 = $1800 (resolved); NVDA unresolved (None) -> skipped.
        let mut quotes = HashMap::new();
        quotes.insert(
            "AAPL".to_owned(),
            Some(quote(
                18_000,
                PriceProvenance::Market { source: "m".into() },
            )),
        );
        quotes.insert("NVDA".to_owned(), None);
        let market = FakeMarket {
            quotes,
            error_on: None,
        };

        let positions = vec![position("AAPL", 10), position("NVDA", 5)];
        let balances = vec![
            balance("Emergency", 500_000, true), // $5000 reserved
            balance("Checking", 100_000, false), // $1000
        ];

        let snap = assemble_snapshot(UserId::generate(), positions, balances, &market, Utc::now())
            .await
            .unwrap();

        // total_invested skips the unresolved NVDA.
        assert_eq!(snap.total_invested, Money::from_minor(180_000));
        // buffer = only the reserved $5000.
        assert_eq!(snap.buffer_total, Money::from_minor(500_000));
        // total_cash = $5000 + $1000.
        assert_eq!(snap.net_worth.total_cash, Money::from_minor(600_000));
        assert_eq!(snap.net_worth.total_positions, Money::from_minor(180_000));
        assert_eq!(snap.net_worth.liabilities, Money::ZERO);
        // net worth = cash + positions - 0 = $6000 + $1800 = $7800.
        assert_eq!(snap.net_worth.total, Money::from_minor(780_000));

        // market_value is None exactly for the unresolved position.
        let nvda = snap
            .positions
            .iter()
            .find(|p| p.position.ticker.as_str() == "NVDA")
            .unwrap();
        assert_eq!(nvda.market_value, None);
        assert_eq!(nvda.quote, None);
        let aapl = snap
            .positions
            .iter()
            .find(|p| p.position.ticker.as_str() == "AAPL")
            .unwrap();
        assert_eq!(aapl.market_value, Some(Money::from_minor(180_000)));
    }

    #[tokio::test]
    async fn manual_provenance_quote_is_consumed_as_the_fallback() {
        // A Manual-provenance quote is treated like any resolved quote.
        let mut quotes = HashMap::new();
        quotes.insert(
            "MSFT".to_owned(),
            Some(quote(40_000, PriceProvenance::Manual)),
        );
        let market = FakeMarket {
            quotes,
            error_on: None,
        };
        let snap = assemble_snapshot(
            UserId::generate(),
            vec![position("MSFT", 2)],
            vec![],
            &market,
            Utc::now(),
        )
        .await
        .unwrap();
        // 2 x $400 = $800.
        assert_eq!(snap.total_invested, Money::from_minor(80_000));
        let msft = &snap.positions[0];
        assert_eq!(
            msft.quote.as_ref().map(|q| &q.provenance),
            Some(&PriceProvenance::Manual)
        );
    }

    #[tokio::test]
    async fn provider_error_propagates() {
        let market = FakeMarket {
            quotes: HashMap::new(),
            error_on: Some("AAPL".to_owned()),
        };
        let out = assemble_snapshot(
            UserId::generate(),
            vec![position("AAPL", 1)],
            vec![],
            &market,
            Utc::now(),
        )
        .await;
        assert_eq!(out, Err(MarketDataError::Api("boom".to_owned())));
    }

    /// Counts calls per ticker and the most calls in flight at once.
    #[derive(Default)]
    struct CountingMarket {
        calls: std::sync::Mutex<HashMap<String, usize>>,
        in_flight: std::sync::atomic::AtomicUsize,
        max_in_flight: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl MarketDataProvider for CountingMarket {
        async fn quote(&self, ticker: &Ticker) -> Result<Option<PriceQuote>, MarketDataError> {
            use std::sync::atomic::Ordering;
            *self
                .calls
                .lock()
                .unwrap()
                .entry(ticker.as_str().to_owned())
                .or_default() += 1;
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(now, Ordering::SeqCst);
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(Some(quote(
                10_000,
                PriceProvenance::Market {
                    source: "test".to_owned(),
                },
            )))
        }
    }

    /// Regression (2026-12-11 prod): ~50 positions fanned out one Finnhub call
    /// each, all at once, so Finnhub answered 429 and the review's news calls
    /// right after it were refused too. Each distinct ticker is now asked once,
    /// a few at a time.
    #[tokio::test]
    async fn each_ticker_is_quoted_once_and_only_a_few_at_a_time() {
        use std::sync::atomic::Ordering;
        let tickers = ["AAA", "BBB", "CCC", "DDD", "EEE", "FFF", "GGG", "HHH"];
        // Every ticker held in three accounts: 24 positions, 8 tickers.
        let positions: Vec<Position> = (0..3)
            .flat_map(|_| tickers.iter().map(|t| position(t, 1)))
            .collect();
        let market = CountingMarket::default();
        let snap = assemble_snapshot(UserId::generate(), positions, vec![], &market, Utc::now())
            .await
            .unwrap();
        assert_eq!(snap.positions.len(), 24, "every position is still priced");
        assert!(snap.positions.iter().all(|p| p.quote.is_some()));
        let calls = market.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 8);
        assert!(calls.values().all(|n| *n == 1), "{calls:?}");
        assert!(market.max_in_flight.load(Ordering::SeqCst) <= QUOTE_CONCURRENCY);
    }

    #[tokio::test]
    async fn empty_positions_assemble_cash_only() {
        let market = FakeMarket {
            quotes: HashMap::new(),
            error_on: None,
        };
        let snap = assemble_snapshot(
            UserId::generate(),
            vec![],
            vec![balance("Checking", 250_000, false)],
            &market,
            Utc::now(),
        )
        .await
        .unwrap();
        assert_eq!(snap.total_invested, Money::ZERO);
        assert_eq!(snap.net_worth.total, Money::from_minor(250_000));
        assert!(snap.positions.is_empty());
    }
}
