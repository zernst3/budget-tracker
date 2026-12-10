//! The review's same-day market research, shown under the insight cards:
//!
//! - **Headlines used**: the Finnhub items the review was given, grouped by
//!   holding, each linked. The review cites them as `[news:ID]`.
//! - **Market-wide**: the general market headlines of the window (the Fed,
//!   Congress, oil, conflicts) the review may cite as possible causes.
//! - **From Google Search**: for holdings that moved with no headline, a
//!   grounded Gemini answer shown exactly as returned, in its own block, with
//!   its source links and Google's Search Suggestions (Google's terms for
//!   grounded results: unmodified, not mixed with other content, suggestions
//!   shown). The suggestions HTML is Google's, so it renders in a sandboxed
//!   frame with no scripts and no access to the app; its links open in a new tab.

use dioxus::prelude::*;

use crate::services::portfolio_review::{ReviewNewsDto, WebResearchDto};

/// The two research blocks; renders nothing when there is neither.
#[component]
pub fn ReviewMarketNews(
    news: Vec<ReviewNewsDto>,
    market_news: Vec<ReviewNewsDto>,
    web_research: Option<WebResearchDto>,
    web_research_note: Option<String>,
) -> Element {
    if news.is_empty()
        && market_news.is_empty()
        && web_research.is_none()
        && web_research_note.is_none()
    {
        return rsx! {};
    }
    rsx! {
        section { class: "review-news",
            h3 { class: "review-news__title", "Today's market news" }
            if !news.is_empty() {
                ul { class: "review-news__list",
                    for n in news {
                        li { key: "{n.ticker}-{n.id}", class: "review-news__item",
                            span { class: "review-news__ticker", "{n.ticker}" }
                            a {
                                href: "{n.url}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                "{n.headline}"
                            }
                            span { class: "review-news__meta",
                                " — {n.source}, {short_time(&n.published_at)} · news:{n.id}"
                            }
                        }
                    }
                }
            }
            if !market_news.is_empty() {
                h4 { class: "review-news__subtitle", "Market-wide" }
                ul { class: "review-news__list",
                    for h in market_news {
                        li { key: "market-{h.id}", class: "review-news__item",
                            a {
                                href: "{h.url}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                "{h.headline}"
                            }
                            span { class: "review-news__meta",
                                " — {h.source}, {short_time(&h.published_at)} · market:{h.id}"
                            }
                        }
                    }
                }
            }
            if let Some(research) = web_research {
                WebResearchBlock { research }
            }
            if let Some(note) = web_research_note {
                p { class: "review-news__note", "{note}" }
            }
        }
    }
}

/// A grounded Google Search answer, unmodified, with its sources and Search
/// Suggestions.
#[component]
fn WebResearchBlock(research: WebResearchDto) -> Element {
    rsx! {
        div { class: "review-news__web",
            h4 { "From Google Search (holdings that moved with no headline)" }
            p { class: "review-news__web-text", "{research.text}" }
            if !research.sources.is_empty() {
                p { class: "review-news__meta", "Sources: " }
                ul { class: "review-news__sources",
                    for (i, s) in research.sources.iter().enumerate() {
                        li { key: "{i}",
                            a {
                                href: "{s.uri}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                "{s.title}"
                            }
                        }
                    }
                }
            }
            if let Some(html) = research.search_suggestions_html {
                iframe {
                    class: "review-news__suggestions",
                    title: "Google Search suggestions",
                    "sandbox": "allow-popups allow-popups-to-escape-sandbox",
                    srcdoc: "{suggestions_doc(&html)}",
                }
            }
        }
    }
}

/// The sandboxed frame's document: Google's suggestions HTML with every link
/// opening in a new tab.
#[must_use]
pub fn suggestions_doc(html: &str) -> String {
    format!(
        "<!doctype html><html><head><base target=\"_blank\"></head><body style=\"margin:0\">{html}</body></html>"
    )
}

/// "Dec 9, 15:02 UTC" from an RFC 3339 time; the raw text if it does not parse.
fn short_time(rfc3339: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(rfc3339).map_or_else(
        |_| rfc3339.to_owned(),
        |t| {
            t.with_timezone(&chrono::Utc)
                .format("%b %-d, %H:%M UTC")
                .to_string()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestion_links_open_in_a_new_tab_and_times_are_short() {
        let doc = suggestions_doc("<a href=\"https://www.google.com/search?q=x\">x</a>");
        assert!(doc.contains("<base target=\"_blank\">"));
        assert!(doc.contains("google.com/search?q=x"));
        assert_eq!(short_time("2026-12-09T15:02:00+00:00"), "Dec 9, 15:02 UTC");
        assert_eq!(short_time("not a time"), "not a time");
    }
}
