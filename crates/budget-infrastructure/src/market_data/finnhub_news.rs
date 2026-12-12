//! Finnhub company news, the [`NewsSource`] adapter for the portfolio review's
//! same-day market context.
//!
//! `GET https://finnhub.io/api/v1/company-news?symbol=<T>&from=<YYYY-MM-DD>&to=<YYYY-MM-DD>`
//! with the key in the `X-Finnhub-Token` header returns a JSON array of items
//! (`category`, `datetime` in epoch seconds, `headline`, `id`, `image`,
//! `related`, `source`, `summary`, `url`). Confirmed against the live API on
//! 2026-12-10 (`ORCH-TRAINING-CUTOFF-1`); the free plan allows 60 calls a
//! minute. The key is the same vault secret the quote adapter reads.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;

use budget_domain::auth::SecretVault;
use budget_domain::market_news::{MarketHeadline, NewsItem, NewsSource};
use budget_domain::portfolio::{MarketDataError, Ticker};

use super::finnhub::FINNHUB_API_KEY_SECRET;

/// The Finnhub company-news endpoint.
const FINNHUB_NEWS_BASE: &str = "https://finnhub.io/api/v1/company-news";

/// The Finnhub general market news feed (`/news?category=general`), confirmed
/// live 2026-12-10: the latest ~100 items with the same fields as company news
/// (Reuters/CNBC: the Fed, Congress, oil, conflicts).
const FINNHUB_MARKET_NEWS_URL: &str = "https://finnhub.io/api/v1/news?category=general";

/// One Finnhub news item (only the fields we use).
#[derive(Debug, Deserialize)]
struct FinnhubNewsItem {
    #[serde(default)]
    datetime: i64,
    #[serde(default)]
    headline: String,
    #[serde(default)]
    id: i64,
    #[serde(default)]
    source: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    url: String,
}

/// The Finnhub [`NewsSource`].
pub struct FinnhubNews {
    vault: Arc<dyn SecretVault>,
    http: reqwest::Client,
    base_url: String,
    market_url: String,
    /// The waits before retrying a 429 (one retry after ~1.5s).
    retry_waits: Vec<std::time::Duration>,
}

impl FinnhubNews {
    /// Build against the live endpoint, reading the key from `vault` per call.
    #[must_use]
    pub fn new(vault: Arc<dyn SecretVault>) -> Self {
        Self::with_base_url(vault, FINNHUB_NEWS_BASE.to_owned())
    }

    /// Build against an explicit base URL (tests).
    #[must_use]
    pub fn with_base_url(vault: Arc<dyn SecretVault>, base_url: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .unwrap_or_default();
        Self {
            vault,
            http,
            base_url,
            market_url: FINNHUB_MARKET_NEWS_URL.to_owned(),
            retry_waits: vec![std::time::Duration::from_millis(1500)],
        }
    }

    /// GET `url` with the key header; the body on success.
    async fn get_body(&self, url: &str) -> Result<String, MarketDataError> {
        let api_key = self
            .vault
            .get_secret(FINNHUB_API_KEY_SECRET)
            .await
            .map_err(|e| MarketDataError::SecretVault(e.to_string()))?;
        // One more try after a short wait on 429: Finnhub's per-second cap
        // clears quickly, and a refused fetch leaves that holding without news
        // in the review (prod 2026-12-11).
        let mut waits = self.retry_waits.iter();
        loop {
            let response = self
                .http
                .get(url)
                .header("X-Finnhub-Token", api_key.as_str())
                .send()
                .await
                .map_err(|e| MarketDataError::Api(format!("finnhub news request failed: {e}")))?;
            let status = response.status();
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                if let Some(wait) = waits.next() {
                    tokio::time::sleep(*wait).await;
                    continue;
                }
                return Err(MarketDataError::RateLimited(format!(
                    "finnhub news http {status}"
                )));
            }
            if !status.is_success() {
                return Err(MarketDataError::Api(format!("finnhub news http {status}")));
            }
            return response
                .text()
                .await
                .map_err(|e| MarketDataError::Api(format!("finnhub news body read failed: {e}")));
        }
    }
}

#[async_trait]
impl NewsSource for FinnhubNews {
    async fn company_news(
        &self,
        ticker: &Ticker,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<Vec<NewsItem>, MarketDataError> {
        // A `Ticker` is validated (letters, digits, '.', '-') and the dates are
        // `YYYY-MM-DD`, so none needs URL-encoding (same shape as the quote URL).
        let url = format!(
            "{base}?symbol={symbol}&from={from}&to={to}",
            base = self.base_url,
            symbol = ticker.as_str(),
        );
        let body = self.get_body(&url).await?;
        parse_finnhub_news(&body, ticker)
    }

    async fn market_news(&self) -> Result<Vec<MarketHeadline>, MarketDataError> {
        let body = self.get_body(&self.market_url).await?;
        Ok(parse_finnhub_news_items(&body)?
            .into_iter()
            .map(
                |(id, headline, summary, source, url, published_at)| MarketHeadline {
                    id,
                    headline,
                    summary,
                    source,
                    url,
                    published_at,
                },
            )
            .collect())
    }
}

/// Parse a `/company-news` body. Items without a headline, a link or a valid
/// publish time are dropped: an undated or unlinked item cannot be cited.
///
/// # Errors
/// [`MarketDataError::Api`] if the body is not a JSON array of news items.
fn parse_finnhub_news(body: &str, ticker: &Ticker) -> Result<Vec<NewsItem>, MarketDataError> {
    Ok(parse_finnhub_news_items(body)?
        .into_iter()
        .map(
            |(id, headline, summary, source, url, published_at)| NewsItem {
                ticker: ticker.clone(),
                id,
                headline,
                summary,
                source,
                url,
                published_at,
            },
        )
        .collect())
}

/// One parsed item: `(id, headline, summary, source, url, published_at)`.
type ParsedItem = (String, String, String, String, String, DateTime<Utc>);

/// Parse a Finnhub news array (company or general feed: same item shape),
/// dropping undated, unlinked or headline-less items.
///
/// # Errors
/// [`MarketDataError::Api`] if the body is not a JSON array of news items.
fn parse_finnhub_news_items(body: &str) -> Result<Vec<ParsedItem>, MarketDataError> {
    let items: Vec<FinnhubNewsItem> = serde_json::from_str(body)
        .map_err(|e| MarketDataError::Api(format!("finnhub news decode failed: {e}")))?;
    Ok(items
        .into_iter()
        .filter_map(|n| {
            let published_at =
                DateTime::from_timestamp(n.datetime, 0).filter(|_| n.datetime > 0)?;
            let url = n.url.trim();
            if n.headline.trim().is_empty() || !url.starts_with("https://") {
                return None;
            }
            Some((
                n.id.to_string(),
                n.headline.trim().to_owned(),
                n.summary.trim().to_owned(),
                n.source.trim().to_owned(),
                url.to_owned(),
                published_at,
            ))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// Regression (prod 2026-12-11): a 429 left the holding with no news.
    #[tokio::test]
    async fn a_rate_limited_news_fetch_is_retried_once() {
        use crate::InMemorySecretVault;
        use crate::advisor::gemini_http::tests::fake_gemini;

        let vault = Arc::new(InMemorySecretVault::new());
        vault
            .set_secret(FINNHUB_API_KEY_SECRET, "TEST-KEY-not-real")
            .await
            .unwrap();
        let body = r#"[{"datetime":1796856708,"headline":"AAPL slips","id":1,"source":"Yahoo","summary":"","url":"https://example.test/a"}]"#;
        let fake = fake_gemini(vec![(429, "{}"), (200, body)]).await;
        let mut news = FinnhubNews::with_base_url(vault.clone(), fake.base.clone());
        news.retry_waits = vec![std::time::Duration::ZERO];
        let ticker = Ticker::try_new("AAPL").unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let items = news.company_news(&ticker, day, day).await.unwrap();
        assert_eq!(items.len(), 1);

        // Still refused after the retry: RateLimited, as before.
        let fake = fake_gemini(vec![(429, "{}"), (429, "{}")]).await;
        let mut news = FinnhubNews::with_base_url(vault, fake.base.clone());
        news.retry_waits = vec![std::time::Duration::ZERO];
        let err = news.company_news(&ticker, day, day).await.unwrap_err();
        assert!(matches!(err, MarketDataError::RateLimited(_)), "{err:?}");
    }

    #[test]
    fn parses_items_and_drops_undated_or_unlinked_ones() {
        let body = r#"[
          {"category":"company","datetime":1796856708,"headline":"AAPL slips","id":144470786,
           "image":"","related":"AAPL","source":"Yahoo","summary":"Shares fell.","url":"https://example.test/a"},
          {"datetime":0,"headline":"No date","id":2,"source":"X","summary":"","url":"https://example.test/b"},
          {"datetime":1796856708,"headline":"No link","id":3,"source":"X","summary":"","url":""},
          {"datetime":1796856708,"headline":"Plain http","id":4,"source":"X","summary":"","url":"http://example.test/d"}
        ]"#;
        let aapl = Ticker::try_new("AAPL").unwrap();
        let items = parse_finnhub_news(body, &aapl).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "144470786");
        assert_eq!(items[0].source, "Yahoo");
        assert_eq!(items[0].published_at.timestamp(), 1_796_856_708);
    }

    #[test]
    fn a_non_array_body_is_an_api_error() {
        let aapl = Ticker::try_new("AAPL").unwrap();
        assert!(matches!(
            parse_finnhub_news(r#"{"error":"bad"}"#, &aapl),
            Err(MarketDataError::Api(_))
        ));
    }
}
