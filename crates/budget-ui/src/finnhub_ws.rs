//! Server-side Finnhub free WebSocket hub (`wss://ws.finnhub.io`) +
//! authenticated SSE fan-out (`GET /api/quotes/stream`) + quiet `/_dioxus`
//! debug WebSocket handler (`BUDGET-AUTH-GATE-1`, `BUDGET-MONEY-1`).
//!
//! Keeps `FINNHUB_API_KEY` strictly on the server while streaming live US
//! equity/ETF trade ticks (up to Finnhub's 50-symbol free cap, always including
//! `SPY` for S&P 500 proxy estimation) to any authenticated `/portfolio` tab.

use std::collections::{BTreeSet, HashMap};
use std::convert::Infallible;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::Extension;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use budget_domain::money::Money;
use chrono::{DateTime, Utc};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tower_sessions::Session;

/// Maximum symbols subscribed on Finnhub's free WebSocket tier.
const MAX_FREE_WS_SYMBOLS: usize = 50;

/// Latest live trade tick received from Finnhub WebSocket.
#[derive(Debug, Clone, Copy)]
pub struct LiveTick {
    /// Trade price in exact [`Money`] (`BUDGET-MONEY-1`).
    pub price: Money,
    /// UTC trade timestamp.
    pub as_of: DateTime<Utc>,
}

/// Whether `ts` falls inside the US regular trading session: Monday to Friday,
/// 09:30 (inclusive) to 16:00 (exclusive) `America/New_York`.
///
/// Live trade prints outside this window (pre-market, after-hours, and trades
/// reported late after the close) are not the price a brokerage values a holding
/// at, so they never replace the official quote. The 16:00 closing print itself is
/// excluded on purpose: the REST quote carries the official close.
#[must_use]
pub fn in_regular_session(ts: DateTime<Utc>) -> bool {
    use chrono::{Datelike, NaiveTime, Weekday};
    use chrono_tz::America::New_York;

    let local = ts.with_timezone(&New_York);
    if matches!(local.weekday(), Weekday::Sat | Weekday::Sun) {
        return false;
    }
    let (Some(open), Some(close)) = (
        NaiveTime::from_hms_opt(9, 30, 0),
        NaiveTime::from_hms_opt(16, 0, 0),
    ) else {
        return false;
    };
    let time = local.time();
    time >= open && time < close
}

/// Whether a live trade print at `as_of` should replace the symbol's `latest`
/// tick: it must fall inside the regular session ([`in_regular_session`]) and
/// must not be older than the tick already held. Out-of-sequence prints (trades
/// reported late with their original, earlier timestamp) carry stale prices and
/// would otherwise drag the displayed value back.
#[must_use]
pub fn accept_live_trade(latest: Option<&LiveTick>, as_of: DateTime<Utc>) -> bool {
    in_regular_session(as_of) && latest.is_none_or(|held| as_of >= held.as_of)
}

/// Shared live-quote hub mounted as an Axum `Extension` and on `PortfolioState`.
pub struct FinnhubLiveHub {
    latest: RwLock<HashMap<String, LiveTick>>,
    subscribed: RwLock<BTreeSet<String>>,
    /// Base prices recorded from initial REST fetches for the opt-in
    /// `SIMULATE_LIVE_QUOTES=1` dev simulator (never populated in production).
    sim_bases: RwLock<HashMap<String, Money>>,
    sim_enabled: bool,
    sub_tx: mpsc::UnboundedSender<String>,
    tick_tx: broadcast::Sender<String>,
    enabled: bool,
}

impl FinnhubLiveHub {
    /// Create a disabled/offline hub (used under `AI_MODE=mock` or when
    /// `FINNHUB_API_KEY` is unset).
    #[must_use]
    pub fn disabled() -> Arc<Self> {
        let (sub_tx, _sub_rx) = mpsc::unbounded_channel();
        let (tick_tx, _tick_rx) = broadcast::channel(64);
        Arc::new(Self {
            latest: RwLock::new(HashMap::new()),
            subscribed: RwLock::new(BTreeSet::new()),
            sim_bases: RwLock::new(HashMap::new()),
            sim_enabled: false,
            sub_tx,
            tick_tx,
            enabled: false,
        })
    }

    /// Spawn the background Finnhub WebSocket client and return the shared hub.
    ///
    /// When `SIMULATE_LIVE_QUOTES=1` is set in the environment (local dev only),
    /// also spawns a 1-second synthetic tick loop around each symbol's real
    /// cached closing price so off-hours testing exercises the exact same
    /// `FinnhubLiveHub` → SSE → WASM → `CachedMarketDataProvider` pipeline.
    #[must_use]
    pub fn spawn(api_key: String) -> Arc<Self> {
        let sim_enabled = std::env::var("SIMULATE_LIVE_QUOTES").ok().as_deref() == Some("1");
        let (sub_tx, sub_rx) = mpsc::unbounded_channel();
        let (tick_tx, _tick_rx) = broadcast::channel(128);
        let mut initial = BTreeSet::new();
        initial.insert("SPY".to_owned());

        let hub = Arc::new(Self {
            latest: RwLock::new(HashMap::new()),
            subscribed: RwLock::new(initial),
            sim_bases: RwLock::new(HashMap::new()),
            sim_enabled,
            sub_tx,
            tick_tx,
            enabled: true,
        });

        let bg = Arc::clone(&hub);
        tokio::spawn(async move {
            run_finnhub_ws_loop(bg, api_key, sub_rx).await;
        });

        if sim_enabled {
            tracing::warn!(
                "SIMULATE_LIVE_QUOTES=1 active: emitting synthetic 1-second ticks for local verification"
            );
            let sim_hub = Arc::clone(&hub);
            tokio::spawn(async move {
                run_simulated_tick_loop(sim_hub).await;
            });
        }

        hub
    }

    /// Record a symbol's real REST price as the anchor for `SIMULATE_LIVE_QUOTES=1`.
    /// No-op when the dev simulator is not enabled.
    pub fn record_base_price(&self, ticker: &str, price: Money) {
        if !self.sim_enabled || !price.is_positive() {
            return;
        }
        let mut guard = self
            .sim_bases
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.entry(ticker.to_owned()).or_insert(price);
    }

    /// Emit one synthetic tick across all recorded base prices (used by the
    /// `SIMULATE_LIVE_QUOTES=1` dev loop and unit tests).
    fn emit_simulated_tick(&self, step: u64) -> bool {
        use rust_decimal::Decimal;

        let bases: Vec<(String, Money)> = self
            .sim_bases
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        if bases.is_empty() {
            return false;
        }

        let now = Utc::now();
        {
            let mut latest = self
                .latest
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (sym, base) in bases {
                // Deterministic per-symbol, per-second jitter in [-25, +25] bps (±0.25%)
                // using exact Decimal arithmetic (`BUDGET-MONEY-1`).
                let mut h = step.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                for b in sym.as_bytes() {
                    h = h.wrapping_mul(31).wrapping_add(u64::from(*b));
                }
                #[allow(clippy::cast_possible_wrap)]
                let bps = ((h % 51) as i64) - 25;
                let factor = Decimal::ONE + Decimal::new(bps, 4);
                let nudged = Money::from_decimal(base.as_decimal() * factor).round_to_cents();
                if nudged.is_positive() {
                    latest.insert(
                        sym,
                        LiveTick {
                            price: nudged,
                            as_of: now,
                        },
                    );
                }
            }
        }
        let _ = self.tick_tx.send("tick".to_owned());
        true
    }

    /// Whether the live WebSocket stream is active.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Ensure each ticker (up to Finnhub's 50-symbol free cap) is subscribed on
    /// the live WebSocket. Always keeps `"SPY"` subscribed for S&P 500 proxy scaling.
    pub fn ensure_subscribed(&self, tickers: &[String]) {
        if !self.enabled {
            return;
        }
        let mut guard = self
            .subscribed
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for raw in tickers {
            if guard.len() >= MAX_FREE_WS_SYMBOLS {
                break;
            }
            let sym = raw.trim().to_ascii_uppercase();
            if sym.is_empty()
                || sym.len() > 6
                || !sym.chars().all(|c| c.is_ascii_uppercase() || c == '.')
            {
                continue;
            }
            if guard.insert(sym.clone()) {
                let _ = self.sub_tx.send(sym);
            }
        }
    }

    /// Read the latest live WebSocket tick for `ticker`, if one has arrived.
    #[must_use]
    pub fn latest_tick(&self, ticker: &str) -> Option<LiveTick> {
        self.latest
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(ticker)
            .copied()
    }

    /// Subscribe to live trade tick notifications (for SSE fan-out).
    #[must_use]
    pub fn subscribe_ticks(&self) -> broadcast::Receiver<String> {
        self.tick_tx.subscribe()
    }
}

#[derive(Debug, Deserialize)]
struct FinnhubWsEnvelope {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    data: Vec<FinnhubWsTrade>,
}

#[derive(Debug, Deserialize)]
struct FinnhubWsTrade {
    s: String,
    p: f64,
    t: i64,
}

// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
async fn run_finnhub_ws_loop(
    hub: Arc<FinnhubLiveHub>,
    api_key: String,
    mut sub_rx: mpsc::UnboundedReceiver<String>,
) {
    // Install the ring CryptoProvider once when both `ring` and `aws-lc-rs` are
    // present in the workspace dependency graph (rustls 0.23 requirement).
    let _ = rustls::crypto::ring::default_provider().install_default();

    let url = format!("wss://ws.finnhub.io/?token={api_key}");
    let mut backoff_secs = 2u64;

    loop {
        match tokio_tungstenite::connect_async(&url).await {
            Ok((ws_stream, _)) => {
                tracing::info!("Finnhub live WebSocket connected");
                backoff_secs = 2;
                let (mut write, mut read) = ws_stream.split();

                // Subscribe to all currently registered symbols.
                let symbols: Vec<String> = hub
                    .subscribed
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .cloned()
                    .collect();
                for sym in symbols {
                    let payload = format!(r#"{{"type":"subscribe","symbol":"{sym}"}}"#);
                    if write.send(Message::Text(payload.into())).await.is_err() {
                        break;
                    }
                }

                let mut ping_interval = tokio::time::interval(Duration::from_secs(25));
                loop {
                    tokio::select! {
                        maybe_sym = sub_rx.recv() => {
                            if let Some(sym) = maybe_sym {
                                let payload = format!(r#"{{"type":"subscribe","symbol":"{sym}"}}"#);
                                if write.send(Message::Text(payload.into())).await.is_err() {
                                    break;
                                }
                            } else {
                                return;
                            }
                        }
                        _ = ping_interval.tick() => {
                            if write.send(Message::Ping(Vec::new().into())).await.is_err() {
                                break;
                            }
                        }
                        maybe_msg = read.next() => {
                            match maybe_msg {
                                Some(Ok(Message::Text(txt))) => {
                                    if let Ok(env) = serde_json::from_str::<FinnhubWsEnvelope>(&txt)
                                        && env.kind == "trade"
                                        && !env.data.is_empty()
                                    {
                                        let mut updated_any = false;
                                        {
                                            let mut guard = hub
                                                .latest
                                                .write()
                                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                                            for trade in env.data {
                                                if trade.p > 0.0
                                                    && trade.p.is_finite()
                                                    && let Ok(price) = Money::try_parse(
                                                        "finnhub_ws_price",
                                                        &trade.p.to_string(),
                                                    )
                                                {
                                                    let as_of = DateTime::from_timestamp_millis(trade.t)
                                                        .unwrap_or_else(Utc::now);
                                                    // Regular-session, in-order prints only:
                                                    // after-hours and late-reported trades
                                                    // never replace the official quote.
                                                    if !accept_live_trade(guard.get(&trade.s), as_of) {
                                                        continue;
                                                    }
                                                    guard.insert(trade.s, LiveTick { price, as_of });
                                                    updated_any = true;
                                                }
                                            }
                                        }
                                        if updated_any {
                                            let _ = hub.tick_tx.send("tick".to_owned());
                                        }
                                    }
                                }
                                Some(Ok(Message::Ping(payload))) => {
                                    let _ = write.send(Message::Pong(payload)).await;
                                }
                                Some(Ok(Message::Close(_))) | None => break,
                                Some(Err(e)) => {
                                    tracing::warn!("Finnhub WebSocket read error: {e}");
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    backoff_secs,
                    "Finnhub WebSocket connect failed; retrying: {e}"
                );
            }
        }

        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        backoff_secs = (backoff_secs * 2).min(60);
    }
}

async fn run_simulated_tick_loop(hub: Arc<FinnhubLiveHub>) {
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut step = 1u64;
    loop {
        interval.tick().await;
        if hub.emit_simulated_tick(step) {
            step = step.wrapping_add(1);
        }
    }
}

/// Authenticated Server-Sent Events endpoint (`GET /api/quotes/stream`) that
/// pushes throttled live-quote notifications to `/portfolio` (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// Returns [`StatusCode::INTERNAL_SERVER_ERROR`] when the session store cannot be
/// read and [`StatusCode::UNAUTHORIZED`] when there is no signed-in user.
pub async fn sse_quotes_handler(
    session: Session,
    Extension(hub): Extension<Arc<FinnhubLiveHub>>,
) -> Result<impl IntoResponse, StatusCode> {
    let authed: Option<serde_json::Value> = session
        .get(crate::services::gate::SESSION_USER_ID_KEY)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if authed.is_none() {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let stream = async_stream_ticks(&hub);
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20))))
}

fn async_stream_ticks(
    hub: &FinnhubLiveHub,
) -> impl futures::Stream<Item = Result<Event, Infallible>> + use<> {
    let rx = hub.subscribe_ticks();
    let is_live = hub.is_enabled();
    let min_gap = Duration::from_secs(1);
    futures::stream::unfold(
        (rx, false, Option::<tokio::time::Instant>::None),
        move |(mut rx, sent_hello, last_sent)| async move {
            if !sent_hello {
                let status = if is_live { "live" } else { "polling" };
                let ev = Event::default().event("status").data(status);
                return Some((Ok(ev), (rx, true, last_sent)));
            }
            match rx.recv().await {
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Coalesce bursty trade ticks to at most 1 browser update per second
                    // while preserving a true 1.0s cadence (zero Finnhub REST calls —
                    // served from CachedMarketDataProvider + WS).
                    if let Some(prev) = last_sent {
                        let elapsed = prev.elapsed();
                        if elapsed < min_gap {
                            tokio::time::sleep(min_gap.saturating_sub(elapsed)).await;
                        }
                    }
                    while rx.try_recv().is_ok() {}
                    let ev = Event::default().event("tick").data("updated");
                    Some((Ok(ev), (rx, true, Some(tokio::time::Instant::now()))))
                }
                Err(broadcast::error::RecvError::Closed) => None,
            }
        },
    )
}

/// Quiet handler for Dioxus's debug hot-reload WebSocket (`/_dioxus`) when
/// running the standalone compiled `debug` server binary, eliminating red
/// retry-spam errors in browser `DevTools`.
pub async fn noop_dev_ws(ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(|mut socket| async move { while let Some(Ok(_)) = socket.recv().await {} })
}

type CachedQuoteEntry = (Option<budget_domain::portfolio::PriceQuote>, DateTime<Utc>);

/// Caching + live-WebSocket-overlaid wrapper around any [`MarketDataProvider`].
///
/// Prevents live WebSocket ticks (every ~3s) or repeated page refreshes from
/// re-calling Finnhub REST `/quote` and hitting the 60 calls/min rate limit:
/// - Calls the inner REST provider at most once every 10 minutes per ticker.
/// - Immediately overlays any fresher live trade tick from [`FinnhubLiveHub`]
///   (recomputing `daily_change` / `daily_change_pct` against `previous_close`).
/// - On a transient REST error or `429`, returns the last-known cached quote
///   instead of degrading the portfolio to `$0.00`.
pub struct CachedMarketDataProvider {
    inner: Arc<dyn budget_domain::portfolio::MarketDataProvider>,
    hub: Arc<FinnhubLiveHub>,
    cache: RwLock<HashMap<String, CachedQuoteEntry>>,
    /// Pace upstream REST quote calls (max 3 concurrent + short spacing) so
    /// multi-tab loads or 25-holding portfolios never trip Finnhub's burst 429.
    fetch_gate: tokio::sync::Semaphore,
    ttl_secs: i64,
}

impl CachedMarketDataProvider {
    /// Wrap `inner` with a 10-minute REST cache and live WebSocket overlay.
    #[must_use]
    pub fn new(
        inner: Arc<dyn budget_domain::portfolio::MarketDataProvider>,
        hub: Arc<FinnhubLiveHub>,
    ) -> Self {
        Self {
            inner,
            hub,
            cache: RwLock::new(HashMap::new()),
            fetch_gate: tokio::sync::Semaphore::new(3),
            ttl_secs: 600,
        }
    }

    fn ws_only_quote(&self, ticker: &str) -> Option<budget_domain::portfolio::PriceQuote> {
        self.hub
            .latest_tick(ticker)
            .map(|tick| budget_domain::portfolio::PriceQuote {
                price: tick.price,
                provenance: budget_domain::portfolio::PriceProvenance::Market {
                    source: "finnhub_ws".to_owned(),
                },
                as_of: tick.as_of,
                daily_change: None,
                daily_change_pct: None,
            })
    }

    fn overlay_ws_tick(
        &self,
        ticker: &str,
        mut quote: budget_domain::portfolio::PriceQuote,
    ) -> budget_domain::portfolio::PriceQuote {
        use rust_decimal::Decimal;
        // Strictly newer only: once the REST quote carries the official close
        // (stamped 16:00 ET), the last in-session tick (before 16:00) no longer
        // overrides it.
        if let Some(tick) = self.hub.latest_tick(ticker)
            && tick.as_of > quote.as_of
        {
            if let Some(old_d) = quote.daily_change {
                let prev_close = quote.price.as_decimal() - old_d.as_decimal();
                if prev_close > Decimal::ZERO {
                    let new_d = tick.price.as_decimal() - prev_close;
                    quote.daily_change = Some(Money::from_decimal(new_d).round_to_cents());
                    quote.daily_change_pct =
                        Some(((new_d / prev_close) * Decimal::from(100)).round_dp(2));
                }
            }
            quote.price = tick.price;
            quote.as_of = tick.as_of;
        }
        quote
    }
}

#[async_trait::async_trait]
impl budget_domain::portfolio::MarketDataProvider for CachedMarketDataProvider {
    async fn quote(
        &self,
        ticker: &budget_domain::portfolio::Ticker,
    ) -> Result<
        Option<budget_domain::portfolio::PriceQuote>,
        budget_domain::portfolio::MarketDataError,
    > {
        let sym = ticker.as_str();
        let now = Utc::now();

        let cached_entry = self
            .cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(sym)
            .cloned();

        // Serve from cache + live WS tick if within TTL (0 REST calls!).
        // Also caches `None` (e.g. workplace 401(k) CITs) so 1-second live ticks
        // never re-query Finnhub REST for unknown tickers.
        if let Some((maybe_quote, fetched_at)) = &cached_entry
            && (now - *fetched_at).num_seconds() < self.ttl_secs
        {
            return Ok(maybe_quote
                .clone()
                .map(|q| self.overlay_ws_tick(sym, q))
                .or_else(|| self.ws_only_quote(sym)));
        }

        // Acquire a paced concurrency slot and re-check the cache (coalesces
        // duplicate tickers like VOO/DGRO across accounts or simultaneous tabs).
        let _permit = self.fetch_gate.acquire().await;
        let now_after = Utc::now();
        let cached_after = self
            .cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(sym)
            .cloned();
        if let Some((maybe_quote, fetched_at)) = &cached_after
            && (now_after - *fetched_at).num_seconds() < self.ttl_secs
        {
            return Ok(maybe_quote
                .clone()
                .map(|q| self.overlay_ws_tick(sym, q))
                .or_else(|| self.ws_only_quote(sym)));
        }

        // Gentle 60ms spacing keeps peak burst well under Finnhub's per-second cap.
        tokio::time::sleep(Duration::from_millis(60)).await;

        // Cache miss or expired: fetch once from REST; on failure/None, fall back
        // to stale cache OR live WebSocket tick rather than zeroing out holdings.
        match self.inner.quote(ticker).await {
            Ok(Some(fresh)) => {
                self.hub.record_base_price(sym, fresh.price);
                {
                    let mut guard = self
                        .cache
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.insert(sym.to_owned(), (Some(fresh.clone()), Utc::now()));
                }
                Ok(Some(self.overlay_ws_tick(sym, fresh)))
            }
            Ok(None) => {
                if let Some((Some(stale), _)) = cached_after {
                    Ok(Some(self.overlay_ws_tick(sym, stale)))
                } else {
                    {
                        let mut guard = self
                            .cache
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.insert(sym.to_owned(), (None, Utc::now()));
                    }
                    Ok(self.ws_only_quote(sym))
                }
            }
            Err(e) => {
                if let Some((Some(stale), _)) = cached_after {
                    tracing::warn!(
                        ticker = sym,
                        "serving cached quote after upstream error: {e}"
                    );
                    Ok(Some(self.overlay_ws_tick(sym, stale)))
                } else if let Some(ws_q) = self.ws_only_quote(sym) {
                    tracing::warn!(ticker = sym, "serving live WS tick after REST error: {e}");
                    Ok(Some(ws_q))
                } else {
                    Err(e)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use rust_decimal::Decimal;

    fn sim_hub_for_test() -> Arc<FinnhubLiveHub> {
        let (sub_tx, _sub_rx) = mpsc::unbounded_channel();
        let (tick_tx, _tick_rx) = broadcast::channel(16);
        Arc::new(FinnhubLiveHub {
            latest: RwLock::new(HashMap::new()),
            subscribed: RwLock::new(BTreeSet::new()),
            sim_bases: RwLock::new(HashMap::new()),
            sim_enabled: true,
            sub_tx,
            tick_tx,
            enabled: true,
        })
    }

    fn et(y: i32, mo: u32, d: u32, h: u32, mi: u32, sec: u32) -> DateTime<Utc> {
        use chrono::TimeZone;
        chrono_tz::America::New_York
            .with_ymd_and_hms(y, mo, d, h, mi, sec)
            .single()
            .map(|t| t.with_timezone(&Utc))
            .expect("valid ET instant")
    }

    #[test]
    fn regular_session_is_weekday_0930_to_before_1600_eastern() {
        // Tuesday 2026-12-08.
        assert!(
            !in_regular_session(et(2026, 12, 8, 9, 29, 59)),
            "pre-market"
        );
        assert!(in_regular_session(et(2026, 12, 8, 9, 30, 0)), "the open");
        assert!(
            in_regular_session(et(2026, 12, 8, 15, 59, 59)),
            "last second"
        );
        assert!(
            !in_regular_session(et(2026, 12, 8, 16, 0, 0)),
            "closing print excluded"
        );
        assert!(
            !in_regular_session(et(2026, 12, 8, 16, 37, 0)),
            "after-hours"
        );
        // Saturday 2026-12-12.
        assert!(!in_regular_session(et(2026, 12, 12, 11, 0, 0)), "weekend");
        // Summer time: Monday 2026-07-13 10:00 EDT.
        assert!(in_regular_session(et(2026, 7, 13, 10, 0, 0)), "EDT session");
    }

    #[test]
    fn late_and_after_hours_prints_never_replace_the_held_tick() {
        let held = LiveTick {
            price: Money::from_decimal(Decimal::new(64975, 2)),
            as_of: et(2026, 12, 8, 15, 59, 50),
        };
        // Newer in-session print: accepted.
        assert!(accept_live_trade(Some(&held), et(2026, 12, 8, 15, 59, 55)));
        // Out-of-sequence print reported late with an earlier timestamp: rejected.
        assert!(!accept_live_trade(Some(&held), et(2026, 12, 8, 14, 10, 0)));
        // After-hours print: rejected even though it is newer.
        assert!(!accept_live_trade(Some(&held), et(2026, 12, 8, 16, 35, 0)));
        // First print of the day, in session: accepted.
        assert!(accept_live_trade(None, et(2026, 12, 8, 9, 31, 0)));
    }

    #[tokio::test]
    async fn the_official_close_wins_over_the_last_in_session_tick() {
        use budget_domain::portfolio::{
            MarketDataError, MarketDataProvider, PriceProvenance, PriceQuote, Ticker,
        };

        // REST quote after the close: official 649.73, stamped 16:00 ET.
        struct CloseQuote;
        #[async_trait::async_trait]
        impl MarketDataProvider for CloseQuote {
            async fn quote(&self, _t: &Ticker) -> Result<Option<PriceQuote>, MarketDataError> {
                Ok(Some(PriceQuote {
                    price: Money::from_decimal(Decimal::new(64973, 2)),
                    provenance: PriceProvenance::Market {
                        source: "finnhub".to_owned(),
                    },
                    as_of: et(2026, 12, 8, 16, 0, 0),
                    daily_change: Some(Money::from_decimal(Decimal::new(557, 2))),
                    daily_change_pct: None,
                }))
            }
        }

        let hub = sim_hub_for_test();
        hub.latest
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                "QQQ".to_owned(),
                LiveTick {
                    price: Money::from_decimal(Decimal::new(64875, 2)),
                    as_of: et(2026, 12, 8, 15, 59, 58),
                },
            );
        let provider = CachedMarketDataProvider::new(Arc::new(CloseQuote), Arc::clone(&hub));
        let ticker = Ticker::try_new("QQQ").expect("valid ticker");
        let quote = provider
            .quote(&ticker)
            .await
            .expect("quote resolves")
            .expect("a price");
        assert_eq!(quote.price, Money::from_decimal(Decimal::new(64973, 2)));

        // During the session a newer tick still overlays the (older) REST quote.
        let mid = provider.overlay_ws_tick(
            "QQQ",
            PriceQuote {
                as_of: et(2026, 12, 8, 15, 50, 0),
                ..quote
            },
        );
        assert_eq!(mid.price, Money::from_decimal(Decimal::new(64875, 2)));
    }

    #[test]
    fn simulated_tick_nudges_recorded_price_and_broadcasts() {
        let hub = sim_hub_for_test();
        let mut rx = hub.subscribe_ticks();
        let base = Money::from_decimal(Decimal::new(50000, 2)); // $500.00
        hub.record_base_price("SPY", base);

        assert!(hub.emit_simulated_tick(1));
        assert_eq!(rx.try_recv().ok().as_deref(), Some("tick"));

        let tick1 = hub.latest_tick("SPY");
        assert!(tick1.is_some());
        if let Some(t1) = tick1 {
            assert!(t1.price.is_positive());
            // Within ±0.25% of $500.00 ($498.75..=$501.25)
            assert!(t1.price.as_decimal() >= Decimal::new(49875, 2));
            assert!(t1.price.as_decimal() <= Decimal::new(50125, 2));
        }

        // Disabled hub ignores record_base_price.
        let off = FinnhubLiveHub::disabled();
        off.record_base_price("SPY", base);
        assert!(!off.emit_simulated_tick(1));
    }
}
