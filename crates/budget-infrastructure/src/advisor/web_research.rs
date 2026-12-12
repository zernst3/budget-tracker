//! Same-day web research with Gemini's "Grounding with Google Search" tool:
//! why holdings with no Finnhub headline moved today.
//!
//! Request shape (confirmed against the Gemini API docs, 2026-12-10,
//! `ORCH-TRAINING-CUTOFF-1`): a normal `generateContent` call with
//! `"tools": [{"google_search": {}}]`. The answer's sources come back in
//! `candidates[0].groundingMetadata` (`groundingChunks[].web.{uri,title}`,
//! `webSearchQueries`, and `searchEntryPoint.renderedContent`, the HTML/CSS of
//! the required Search Suggestions).
//!
//! Google's terms for grounded results apply to how the app shows this: the
//! grounded text is shown to the owner unmodified and not mixed with other
//! content, together with its Search Suggestions. So this research is never fed
//! into the portfolio review; the UI renders it as its own block.
//!
//! An answer that comes back WITHOUT grounding metadata did not come from a
//! search: it would be the model's memory, so it is discarded
//! (`NO_FABRICATION_RULE`).

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;

use budget_domain::auth::SecretVault;
use budget_domain::portfolio::AdvisorError;

use super::gemini::GEMINI_API_KEY_SECRET;

/// The most holdings researched in one call (keeps searches, and cost, small).
pub const MAX_RESEARCHED_MOVES: usize = 8;

/// One holding's move today, the research input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldingMove {
    /// The ticker.
    pub ticker: String,
    /// Today's change in percent, as the quote reported it (e.g. "-2.41").
    pub change_pct: String,
}

/// One web source a grounded answer used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSource {
    /// The page title (Google gives the site name).
    pub title: String,
    /// The link (a Google redirect URL to the page).
    pub uri: String,
}

/// A grounded answer: shown as is, with its sources and Search Suggestions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebResearch {
    /// The model's answer, unmodified.
    pub text: String,
    /// The pages it was grounded in.
    pub sources: Vec<WebSource>,
    /// Google's Search Suggestions HTML (`searchEntryPoint.renderedContent`).
    pub search_suggestions_html: Option<String>,
}

/// The Gemini web-research client.
pub struct GeminiWebResearch {
    vault: Arc<dyn SecretVault>,
    /// The models to try in order (the chosen one, then its fallbacks).
    chain: Vec<String>,
    http: reqwest::Client,
}

impl GeminiWebResearch {
    /// Build for the config-resolved `model_id` (validated by the caller).
    #[must_use]
    pub fn new(vault: Arc<dyn SecretVault>, model_id: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(90))
            .build()
            .unwrap_or_default();
        Self {
            vault,
            chain: vec![model_id],
            http,
        }
    }

    /// Fall back down `allowed` after the first model when it stays busy
    /// ([`super::gemini_http::fallback_chain`]).
    #[must_use]
    pub fn with_fallbacks(mut self, allowed: &[String]) -> Self {
        if let Some(first) = self.chain.first().cloned() {
            self.chain = super::gemini_http::fallback_chain(&first, allowed);
        }
        self
    }

    /// Research why `moves` happened on `today` (at most
    /// [`MAX_RESEARCHED_MOVES`]). `Ok(None)` when there is nothing to research
    /// or the answer was not grounded in a search.
    ///
    /// # Errors
    /// [`AdvisorError`] on a vault, transport or HTTP failure.
    pub async fn explain_moves(
        &self,
        moves: &[HoldingMove],
        today: chrono::NaiveDate,
    ) -> Result<Option<WebResearch>, AdvisorError> {
        if moves.is_empty() {
            return Ok(None);
        }
        let api_key = self
            .vault
            .get_secret(GEMINI_API_KEY_SECRET)
            .await
            .map_err(|e| AdvisorError::SecretVault(e.to_string()))?;
        let body = json!({
            "systemInstruction": { "parts": [{ "text": super::NO_FABRICATION_RULE }] },
            "contents": [{ "parts": [{ "text": research_prompt(moves, today) }] }],
            "tools": [{ "google_search": {} }],
        });
        // Retry a busy model, then fall back down the chain (backlog item 26).
        let raw = super::gemini_http::post_generate(
            &self.http,
            &super::gemini_http::api_base(),
            api_key.as_str(),
            &self.chain,
            "web_research",
            &body,
            &super::gemini_http::RetryPolicy::interactive(),
        )
        .await?
        .body;
        parse_grounded_answer(&raw)
    }
}

/// The research question. Plain text out (structured output is not used with
/// the search tool here).
fn research_prompt(moves: &[HoldingMove], today: chrono::NaiveDate) -> String {
    let mut prompt = format!(
        "Search the web for news published on {today} or the trading day before \
         that explains why each of these holdings moved today. For each ticker \
         write one short paragraph starting with the ticker: the event or report \
         that moved it, who reported it and when. Use only what the search \
         results say. If the results do not explain a move, write that no \
         explanation was found for it. Do not guess, and do not give investment \
         advice.\n\nHoldings and today's change:\n"
    );
    for m in moves.iter().take(MAX_RESEARCHED_MOVES) {
        prompt.push_str("- ");
        prompt.push_str(&m.ticker);
        prompt.push_str(": ");
        prompt.push_str(&m.change_pct);
        prompt.push_str("%\n");
    }
    prompt
}

#[derive(Debug, Deserialize)]
struct GroundedEnvelope {
    #[serde(default)]
    candidates: Vec<GroundedCandidate>,
}

#[derive(Debug, Deserialize)]
struct GroundedCandidate {
    #[serde(default)]
    content: Option<GroundedContent>,
    #[serde(default, rename = "groundingMetadata")]
    grounding_metadata: Option<GroundingMetadata>,
}

#[derive(Debug, Deserialize)]
struct GroundedContent {
    #[serde(default)]
    parts: Vec<GroundedPart>,
}

#[derive(Debug, Deserialize)]
struct GroundedPart {
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GroundingMetadata {
    #[serde(default, rename = "groundingChunks")]
    grounding_chunks: Vec<GroundingChunk>,
    #[serde(default, rename = "searchEntryPoint")]
    search_entry_point: Option<SearchEntryPoint>,
}

#[derive(Debug, Deserialize)]
struct GroundingChunk {
    #[serde(default)]
    web: Option<WebChunk>,
}

#[derive(Debug, Deserialize)]
struct WebChunk {
    #[serde(default)]
    uri: String,
    #[serde(default)]
    title: String,
}

#[derive(Debug, Deserialize)]
struct SearchEntryPoint {
    #[serde(default, rename = "renderedContent")]
    rendered_content: Option<String>,
}

/// Parse a grounded `generateContent` body. `Ok(None)` when the answer is
/// empty or carries no web sources (not grounded in a search).
///
/// # Errors
/// [`AdvisorError::Parse`] if the body is not a Gemini response envelope.
fn parse_grounded_answer(raw: &str) -> Result<Option<WebResearch>, AdvisorError> {
    let envelope: GroundedEnvelope = serde_json::from_str(raw)
        .map_err(|e| AdvisorError::Parse(format!("gemini grounded envelope decode failed: {e}")))?;
    let Some(candidate) = envelope.candidates.into_iter().next() else {
        return Ok(None);
    };
    let text: String = candidate
        .content
        .map(|c| c.parts.into_iter().filter_map(|p| p.text).collect())
        .unwrap_or_default();
    let Some(meta) = candidate.grounding_metadata else {
        return Ok(None);
    };
    let sources: Vec<WebSource> = meta
        .grounding_chunks
        .into_iter()
        .filter_map(|c| c.web)
        .filter(|w| w.uri.starts_with("https://"))
        .map(|w| WebSource {
            title: w.title,
            uri: w.uri,
        })
        .collect();
    if text.trim().is_empty() || sources.is_empty() {
        return Ok(None);
    }
    Ok(Some(WebResearch {
        text: text.trim().to_owned(),
        sources,
        search_suggestions_html: meta
            .search_entry_point
            .and_then(|s| s.rendered_content)
            .filter(|h| !h.trim().is_empty()),
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn a_grounded_answer_keeps_its_text_sources_and_suggestions() {
        let raw = r#"{"candidates":[{"content":{"parts":[{"text":"MSFT: fell after a report."}]},
          "groundingMetadata":{"webSearchQueries":["MSFT stock news"],
            "searchEntryPoint":{"renderedContent":"<div class=\"chips\">MSFT stock news</div>"},
            "groundingChunks":[{"web":{"uri":"https://vertexaisearch.cloud.google.com/x","title":"reuters.com"}}]}}]}"#;
        let research = parse_grounded_answer(raw).unwrap().unwrap();
        assert_eq!(research.text, "MSFT: fell after a report.");
        assert_eq!(research.sources.len(), 1);
        assert_eq!(research.sources[0].title, "reuters.com");
        assert!(research.search_suggestions_html.unwrap().contains("chips"));
    }

    #[test]
    fn an_ungrounded_answer_is_discarded() {
        let raw =
            r#"{"candidates":[{"content":{"parts":[{"text":"MSFT fell because of rates."}]}}]}"#;
        assert_eq!(parse_grounded_answer(raw).unwrap(), None);
        let no_web = r#"{"candidates":[{"content":{"parts":[{"text":"x"}]},"groundingMetadata":{"groundingChunks":[]}}]}"#;
        assert_eq!(parse_grounded_answer(no_web).unwrap(), None);
    }

    #[test]
    fn the_prompt_names_the_day_and_caps_the_holdings() {
        let moves: Vec<HoldingMove> = (0..12)
            .map(|i| HoldingMove {
                ticker: format!("T{i}"),
                change_pct: "-1.5".to_owned(),
            })
            .collect();
        let prompt = research_prompt(
            &moves,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 9).unwrap(),
        );
        assert!(prompt.contains("2026-12-09"));
        assert!(prompt.contains("- T7: -1.5%"));
        assert!(!prompt.contains("- T8:"));
        assert!(prompt.contains("Do not guess"));
    }
}
