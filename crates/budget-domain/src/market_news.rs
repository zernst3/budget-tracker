//! Same-day market news for the portfolio review (Phase 7 context enrichment).
//!
//! The review explains why a holding moved today only from dated, linked news
//! items it is given (the no-fabrication rule): a [`NewsSource`] adapter
//! (Finnhub `/company-news`) fetches them, [`pick_headlines`] keeps the few most
//! relevant per ticker, and the advisor shows them to the model as NON-citable
//! context. Nothing here is reconciled as a claim; the items carry their source
//! and URL so the UI can link every one.

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::portfolio::{MarketDataError, Ticker};

/// The most headlines kept per ticker (keeps the prompt small and stable).
pub const MAX_HEADLINES_PER_TICKER: usize = 3;

/// The longest summary kept, in characters (a cut summary ends with "…").
pub const MAX_SUMMARY_CHARS: usize = 280;

/// One dated news item about a holding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewsItem {
    /// The holding it was fetched for.
    pub ticker: Ticker,
    /// The provider's id for the item (cited by the model, checked by us).
    pub id: String,
    /// The headline.
    pub headline: String,
    /// The provider's summary, cut to [`MAX_SUMMARY_CHARS`].
    pub summary: String,
    /// The publisher (e.g. "Reuters").
    pub source: String,
    /// The article link.
    pub url: String,
    /// When it was published (UTC).
    pub published_at: DateTime<Utc>,
}

/// The news port: company news for one ticker published between two dates
/// (inclusive). `Ok(vec![])` means no news, not an error.
#[async_trait]
pub trait NewsSource: Send + Sync {
    /// News for `ticker` published from `from` to `to` (inclusive).
    ///
    /// # Errors
    /// [`MarketDataError`] on an API, rate-limit or vault failure.
    async fn company_news(
        &self,
        ticker: &Ticker,
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<Vec<NewsItem>, MarketDataError>;
}

/// The few headlines worth showing for `ticker`, newest first.
///
/// A provider's "company news" for a ticker includes stories that only mention
/// it in passing (an AAPL query returns a Cintas story), so an item that names
/// the ticker in its headline ranks above one that names it only in the
/// summary, which ranks above one that names it nowhere. Duplicate headlines
/// (the same story from two feeds) are kept once. At most `max` are returned.
#[must_use]
pub fn pick_headlines(mut items: Vec<NewsItem>, ticker: &Ticker, max: usize) -> Vec<NewsItem> {
    let symbol = ticker.as_str();
    let relevance = |item: &NewsItem| {
        // Headline mention outranks a summary mention, which outranks none.
        u8::from(mentions(&item.headline, symbol)) * 2 + u8::from(mentions(&item.summary, symbol))
    };
    items.sort_by(|a, b| {
        relevance(b)
            .cmp(&relevance(a))
            .then(b.published_at.cmp(&a.published_at))
            .then(a.id.cmp(&b.id))
    });
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for mut item in items {
        let key = item.headline.trim().to_ascii_lowercase();
        if key.is_empty() || seen.contains(&key) {
            continue;
        }
        seen.push(key);
        item.summary = cut(&item.summary, MAX_SUMMARY_CHARS);
        out.push(item);
        if out.len() == max {
            break;
        }
    }
    out
}

/// Whether `text` names `symbol` as a whole word ("AAPL", "(AAPL)", "NASDAQ:AAPL"),
/// case-sensitively, so a short symbol is not found inside ordinary words.
fn mentions(text: &str, symbol: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .any(|word| word.trim_end_matches('.') == symbol)
}

/// `text` cut to at most `max` characters on a character boundary, ending with
/// "…" when cut.
fn cut(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use chrono::TimeZone;

    use super::*;

    fn item(id: &str, headline: &str, summary: &str, hour: u32) -> NewsItem {
        NewsItem {
            ticker: Ticker::try_new("AAPL").unwrap(),
            id: id.to_owned(),
            headline: headline.to_owned(),
            summary: summary.to_owned(),
            source: "Reuters".to_owned(),
            url: format!("https://example.test/{id}"),
            published_at: Utc.with_ymd_and_hms(2026, 12, 9, hour, 0, 0).unwrap(),
        }
    }

    #[test]
    fn headlines_naming_the_ticker_come_first_then_newest() {
        let aapl = Ticker::try_new("AAPL").unwrap();
        let picked = pick_headlines(
            vec![
                item(
                    "1",
                    "Cintas draws a billionaire's bet",
                    "CTAS is ninth.",
                    15,
                ),
                item("2", "Apple (AAPL) slips on supplier report", "", 12),
                item("3", "Tech stocks rally", "Gains led by AAPL and MSFT.", 14),
                item("4", "AAPL hits a record", "", 9),
            ],
            &aapl,
            3,
        );
        let ids: Vec<&str> = picked.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["2", "4", "3"]);
    }

    #[test]
    fn duplicate_headlines_are_kept_once_and_long_summaries_are_cut() {
        let aapl = Ticker::try_new("AAPL").unwrap();
        let long = "x".repeat(MAX_SUMMARY_CHARS + 50);
        let picked = pick_headlines(
            vec![
                item("1", "AAPL beats estimates", &long, 10),
                item("2", "  aapl BEATS estimates ", "", 11),
            ],
            &aapl,
            3,
        );
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].summary.chars().count(), MAX_SUMMARY_CHARS);
        assert!(picked[0].summary.ends_with('…'));
    }

    #[test]
    fn a_symbol_is_matched_only_as_a_whole_word() {
        assert!(mentions("Shares of NASDAQ:AAPL fell", "AAPL"));
        assert!(mentions("Apple (AAPL).", "AAPL"));
        assert!(!mentions("AAPLX is a different fund", "AAPL"));
        assert!(mentions("BRK.B gains", "BRK.B"));
    }
}
