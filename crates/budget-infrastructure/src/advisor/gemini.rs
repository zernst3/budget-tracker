//! The real Gemini [`InvestmentAdvisor`] HTTP adapter (`docs/AI_FEATURE_DESIGN.md
//! §Phase 6`).
//!
//! Builds the grounding prompt from a [`PortfolioSnapshot`], calls Google's
//! Generative Language `generateContent` endpoint with `responseMimeType:
//! application/json` + a `responseSchema` mirroring the `Claim`/`ClaimSubject`
//! shape (§0.5), computes `prompt_hash = sha256(rendered_prompt)`, and parses the
//! response through the SAME [`parse_advisor_response`] path the mock uses (so the
//! firewall contract is identical). A parse failure is [`AdvisorError::Parse`]
//! carrying the raw output.
//!
//! ## Provider note
//!
//! This adapter targets **Google Gemini** (the `generativelanguage.googleapis.com`
//! REST API), NOT an Anthropic/Claude model — the wire shape here
//! (`generationConfig.responseSchema`, `candidates[].finishReason`,
//! `parts[0].text`) is Google's. The model id is config-resolved
//! (`ORCH-TRAINING-CUTOFF-1`); no model id, endpoint, or rate limit is hardcoded
//! as fact beyond the seeded-default config string the caller passes in.
//!
//! ## Secret handling (`BUDGET-PLAID-TOKEN-VAULT-1`)
//!
//! The API key is read from the [`SecretVault`] at call time (never from
//! config/env/logs) under the secret name [`GEMINI_API_KEY_SECRET`]. It is placed
//! ONLY in the `x-goog-api-key` request header sent to Google; it is never
//! logged, never put in an error payload, and never stored. [`AdvisorError`]
//! carries only
//! `String` descriptions of the failure category (§0.3), never the key or a raw
//! Gemini error object.
//!
//! ## Verification boundary
//!
//! The live network path (real key + real Google endpoint) cannot be exercised in
//! CI. It is covered indirectly: the parse path is tested against a captured
//! real-shaped fixture, the `prompt_hash` is tested for determinism, and the
//! whole reconciliation firewall is proven against the mock (§Phase 5). The true
//! live smoke test is a human step.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use budget_domain::auth::SecretVault;
use budget_domain::portfolio::{
    AdvisorError, AdvisorOutput, InvestmentAdvisor, PortfolioSnapshot, PriceProvenance,
};

use super::wire::{GeminiResponse, parse_advisor_response};

/// The vault secret name the Gemini API key is read under
/// (`BUDGET-PLAID-TOKEN-VAULT-1`: the key lives ONLY in the vault, never in
/// config/env/logs). The vault maps this name to the live key.
pub const GEMINI_API_KEY_SECRET: &str = "gemini-api-key";

/// The Generative Language API base (the `v1beta` `generateContent` surface).
/// Not a model id or a rate limit — the endpoint shape itself
/// (`ORCH-TRAINING-CUTOFF-1`: confirm at build/smoke time, treat as best-effort).
pub(crate) const GEMINI_API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";

/// The real Gemini-backed [`InvestmentAdvisor`].
///
/// Holds the secret vault (for the API key, resolved per call) and the
/// config-resolved `model_id` (never hardcoded — `ORCH-TRAINING-CUTOFF-1`).
pub struct GeminiAdvisor {
    vault: Arc<dyn SecretVault>,
    model_id: String,
    /// The models to try, in order: `model_id` first, then its fallbacks
    /// (backlog item 26). Just `[model_id]` unless [`Self::with_fallbacks`].
    chain: Vec<String>,
    /// The `generateContent` base ([`super::gemini_http::api_base`]).
    base: String,
    policy: super::gemini_http::RetryPolicy,
    http: reqwest::Client,
}

impl GeminiAdvisor {
    /// Build the advisor from the secret vault and the config-resolved `model_id`.
    ///
    /// `model_id` must come from configuration (`GEMINI_MODEL_IDS` allow-list,
    /// validated by the caller) — never a hardcoded literal
    /// (`ORCH-TRAINING-CUTOFF-1`).
    #[must_use]
    pub fn new(vault: Arc<dyn SecretVault>, model_id: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_mins(1))
            .build()
            .unwrap_or_default();
        Self {
            vault,
            chain: vec![model_id.clone()],
            model_id,
            base: super::gemini_http::api_base(),
            policy: super::gemini_http::RetryPolicy::interactive(),
            http,
        }
    }

    /// Fall back down `allowed` (the `GEMINI_MODEL_IDS` order) when the chosen
    /// model stays busy: only to the models AFTER it
    /// ([`super::gemini_http::fallback_chain`]).
    #[must_use]
    pub fn with_fallbacks(mut self, allowed: &[String]) -> Self {
        self.chain = super::gemini_http::fallback_chain(&self.model_id, allowed);
        self
    }

    /// Point at another endpoint with another retry policy (tests).
    #[cfg(test)]
    fn with_endpoint(mut self, base: &str, policy: super::gemini_http::RetryPolicy) -> Self {
        self.base = base.to_owned();
        self.policy = policy;
        self
    }

    /// The JSON `responseSchema` the model must conform to (§0.5). Identical for
    /// every model. The subject `type` enum is EXACTLY
    /// `["position","buffer","net_worth","cost_basis_gain"]` and the per-rec
    /// `confidence` enum is EXACTLY `["high","medium","low"]` — these strings are
    /// shared with `wire.rs`'s mapping and the fixtures; a drift fails the mock's
    /// round-trip test.
    ///
    /// Money/percentage cross as STRINGS (parsed to `Money`/`Decimal` in
    /// `wire.rs`, `BUDGET-MONEY-1`); `cited_percentage` is a RATIO in `[0,1]`
    /// (the schema description instructs the model accordingly, §0.5).
    #[must_use]
    fn response_schema() -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "recommendations": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string" },
                            "rationale": { "type": "string" },
                            "confidence": {
                                "type": "string",
                                "enum": ["high", "medium", "low"]
                            },
                            "claims": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "subject": {
                                            "type": "object",
                                            "properties": {
                                                "type": {
                                                    "type": "string",
                                                    "enum": [
                                                        "position",
                                                        "buffer",
                                                        "net_worth",
                                                        "cost_basis_gain"
                                                    ]
                                                },
                                                "ticker": { "type": "string" }
                                            },
                                            "required": ["type"]
                                        },
                                        "cited_value": {
                                            "type": "string",
                                            "description": "An exact decimal money string, e.g. \"1800.00\". Never a number, never a currency symbol."
                                        },
                                        "cited_percentage": {
                                            "type": "string",
                                            "description": "Optional. The position's share of the invested total as a RATIO in [0,1] (e.g. \"0.42\" for 42%), NOT a 0-100 percentage. Only valid on a `position` subject."
                                        }
                                    },
                                    "required": ["subject", "cited_value"]
                                }
                            }
                        },
                        "required": ["title", "rationale", "confidence", "claims"]
                    }
                }
            },
            "required": ["recommendations"]
        })
    }

    /// Render the grounding prompt from the snapshot. The exact text is hashed to
    /// `prompt_hash`, so it must be DETERMINISTIC for a fixed snapshot (no
    /// timestamps-of-now, no map iteration order). Positions render in their
    /// stored order; figures are exact decimal strings (`BUDGET-MONEY-1`).
    #[must_use]
    fn render_prompt(snapshot: &PortfolioSnapshot) -> String {
        let mut prompt = String::new();
        prompt.push_str(
            "You are a portfolio-review assistant. You are given a grounded \
             snapshot of a user's investment portfolio. ",
        );
        let market_summary =
            snapshot.review_kind == budget_domain::portfolio::ReviewKind::MarketSummary;
        prompt.push_str(if market_summary {
            "Summarize today's market and the holdings' moves for the owner, \
             as asked at the end. "
        } else if snapshot.goals.is_some() {
            "Answer the owner's questions listed at the end, against their \
             goals. "
        } else {
            "Produce concise, actionable recommendations. "
        });
        prompt.push_str(
            "Every numeric claim you make MUST cite a \
             figure that appears in the snapshot below, as an exact decimal money \
             string. Allowed claim subjects: a position's market value \
             (`position` + ticker), the reserved cash buffer (`buffer`), total \
             net worth (`net_worth`), or a position's unrealized gain \
             (`cost_basis_gain` + ticker). For a `position` claim you MAY also \
             cite `cited_percentage` as the position's share of the invested \
             total, expressed as a RATIO in [0,1]. Do not invent tickers or \
             figures.\n\n",
        );

        prompt.push_str("=== PORTFOLIO SNAPSHOT ===\n");
        let _ = writeln!(prompt, "captured_at: {}", snapshot.captured_at.to_rfc3339());
        let _ = writeln!(
            prompt,
            "net_worth.total: {}",
            snapshot.net_worth.total.as_decimal()
        );
        let _ = writeln!(
            prompt,
            "total_invested: {}",
            snapshot.total_invested.as_decimal()
        );
        let _ = writeln!(
            prompt,
            "reserved_buffer_total: {}",
            snapshot.buffer_total.as_decimal()
        );

        prompt.push_str("\n-- positions --\n");
        for pp in &snapshot.positions {
            let market_value = pp
                .market_value
                .map_or_else(|| "UNRESOLVED".to_owned(), |m| m.as_decimal().to_string());
            let cost_basis = pp
                .position
                .cost_basis
                .map_or_else(|| "unknown".to_owned(), |m| m.as_decimal().to_string());
            let source = match pp.quote.as_ref().map(|q| &q.provenance) {
                Some(PriceProvenance::Market { source }) => source.clone(),
                Some(PriceProvenance::Manual) => "manual".to_owned(),
                None => "none".to_owned(),
            };
            let _ = writeln!(
                prompt,
                "  {ticker}: account={account} shares={shares} \
                 market_value={market_value} cost_basis={cost_basis} \
                 price_source={source}",
                ticker = pp.position.ticker.as_str(),
                account = pp.position.account_label,
                shares = pp.position.shares,
            );
        }

        prompt.push_str("\n-- cash balances --\n");
        for cb in &snapshot.cash_balances {
            let _ = writeln!(
                prompt,
                "  {label}: balance={balance} reserved={reserved}",
                label = cb.account_label,
                balance = cb.balance.as_decimal(),
                reserved = cb.reserved,
            );
        }

        // Phase 7: same-day news as NON-citable context (owner decision
        // 2026-12-10). It is never reconciled and has no `ClaimSubject`; the model
        // may explain a move only from these items and must name them.
        render_market_context(&mut prompt, snapshot);

        // Stage 4: the owner's goals, rounded projection figures (citable only
        // as `[fig:ID]`) and the fixed questions, last so they are read last.
        if market_summary {
            super::market_summary_prompt::render_market_summary_request(&mut prompt);
        } else if let Some(goals) = &snapshot.goals {
            super::goals_prompt::render_goals(&mut prompt, goals);
        }

        prompt
    }
}

/// The Gemini `generateContent` request body (the wire OUT shape).
///
/// Lives here (not in `wire.rs`, which holds the response/IN shapes) because it
/// is request-only. `generationConfig` carries the structured-output config
/// (§Phase 6): `responseMimeType: application/json` + the `responseSchema`.
#[derive(Debug, Serialize)]
struct GeminiRequest {
    /// Always [`super::NO_FABRICATION_RULE`].
    #[serde(rename = "systemInstruction")]
    system_instruction: RequestContent,
    contents: Vec<RequestContent>,
    #[serde(rename = "generationConfig")]
    generation_config: GenerationConfig,
}

#[derive(Debug, Serialize)]
struct RequestContent {
    parts: Vec<RequestPart>,
}

#[derive(Debug, Serialize)]
struct RequestPart {
    text: String,
}

#[derive(Debug, Serialize)]
struct GenerationConfig {
    #[serde(rename = "responseMimeType")]
    response_mime_type: String,
    #[serde(rename = "responseSchema")]
    response_schema: serde_json::Value,
}

#[async_trait]
impl InvestmentAdvisor for GeminiAdvisor {
    async fn recommend(&self, snapshot: &PortfolioSnapshot) -> Result<AdvisorOutput, AdvisorError> {
        // 1. Resolve the API key from the vault (never logged; §0.3).
        let api_key = self
            .vault
            .get_secret(GEMINI_API_KEY_SECRET)
            .await
            .map_err(|e| AdvisorError::SecretVault(e.to_string()))?;

        // 2. Render the prompt and hash it (over the EXACT bytes sent).
        let rendered_prompt = Self::render_prompt(snapshot);
        let prompt_hash = sha256_hex(&rendered_prompt);

        // 3. Build the structured-output request.
        let body = GeminiRequest {
            system_instruction: RequestContent {
                parts: vec![RequestPart {
                    text: super::NO_FABRICATION_RULE.to_owned(),
                }],
            },
            contents: vec![RequestContent {
                parts: vec![RequestPart {
                    text: rendered_prompt,
                }],
            }],
            generation_config: GenerationConfig {
                response_mime_type: "application/json".to_owned(),
                response_schema: Self::response_schema(),
            },
        };

        // 4. Call Gemini: retry a busy model, then fall back down the chain
        // (backlog item 26). The key rides only in the `x-goog-api-key` header
        // and is redacted from every log and error (`gemini_http`).
        let body = serde_json::to_value(&body)
            .map_err(|e| AdvisorError::Api(format!("gemini request encode failed: {e}")))?;
        let answer = super::gemini_http::post_generate(
            &self.http,
            &self.base,
            api_key.as_str(),
            &self.chain,
            "portfolio_review",
            &body,
            &self.policy,
        )
        .await?;
        if !answer.skipped.is_empty() {
            tracing::info!(
                answered_by = %answer.model_id,
                skipped = ?answer.skipped,
                "portfolio review fell back to another model"
            );
        }

        // 6. Deserialize the envelope, then map through the SAME wire->domain path
        // the mock uses. A decode/parse failure is a Parse error carrying the raw
        // body (the use-case persists it as MalformedOutput).
        let raw_body = answer.body;
        let envelope: GeminiResponse = serde_json::from_str(&raw_body).map_err(|e| {
            AdvisorError::Parse(format!("gemini response envelope decode failed: {e}"))
        })?;
        let mut output = parse_advisor_response(envelope)?;

        // 7. The real adapter fills prompt_hash over the rendered prompt (the mock
        // stubs it empty).
        output.prompt_hash = prompt_hash;
        if answer.model_id != self.model_id {
            output.answered_by = Some(answer.model_id);
        }
        Ok(output)
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }
}

/// Append the `=== MARKET CONTEXT (not citable) ===` block: each priced
/// holding's move today (when the quote reports one) and the headlines fetched
/// for it, each with its id, source, publish time and URL. Deterministic for a
/// fixed snapshot (positions in stored order, news in snapshot order).
fn render_market_context(prompt: &mut String, snapshot: &PortfolioSnapshot) {
    prompt.push_str(
        "\n=== MARKET CONTEXT (not citable) ===\n\
         Today's moves and the news published today or yesterday about the \
         holdings. These are NOT snapshot figures: never cite them in a claim. \
         When you explain why a holding moved, use ONLY the news items below, \
         name the source and quote the item id like [news:ID]. If no item \
         explains a move, say that no news was found for it; never guess a \
         reason, an event or a number that is not written in an item. \
         The market-wide news at the end (rates, legislation, oil, conflicts) \
         is not about any one holding: cite it as [market:ID] and present it \
         only as a POSSIBLE cause, and only when the item concerns the \
         holding's company, its industry, or a broad market driver. \
         When naming any holding in news or narrative text, format it as \
         \"Company Name (TICKER)\" when the company or fund name is known \
         (otherwise use the bare ticker).\n",
    );
    let mut listed: Vec<&str> = Vec::new();
    for pp in &snapshot.positions {
        let ticker = pp.position.ticker.as_str();
        if listed.contains(&ticker) {
            continue;
        }
        listed.push(ticker);
        let change = pp
            .quote
            .as_ref()
            .and_then(|q| q.daily_change_pct)
            .map_or_else(|| "unknown".to_owned(), |pct| format!("{pct}%"));
        let items: Vec<_> = snapshot
            .news
            .iter()
            .filter(|n| n.ticker.as_str() == ticker)
            .collect();
        let _ = writeln!(prompt, "  {ticker}: change_today={change}");
        if items.is_empty() {
            prompt.push_str("    (no news found)\n");
        }
        for n in items {
            let _ = writeln!(
                prompt,
                "    [news:{id}] {published} {source}: {headline} | {summary} | {url}",
                id = n.id,
                published = n.published_at.to_rfc3339(),
                source = n.source,
                headline = n.headline,
                summary = n.summary,
                url = n.url,
            );
        }
    }
    prompt.push_str("  -- market-wide news --\n");
    if snapshot.market_news.is_empty() {
        prompt.push_str("    (none)\n");
    }
    for h in &snapshot.market_news {
        let _ = writeln!(
            prompt,
            "    [market:{id}] {published} {source}: {headline} | {summary} | {url}",
            id = h.id,
            published = h.published_at.to_rfc3339(),
            source = h.source,
            headline = h.headline,
            summary = h.summary,
            url = h.url,
        );
    }
}

/// Hex-encoded SHA-256 of the rendered prompt (`prompt_hash`).
#[must_use]
fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

/// Defensively strip the API key from any error string before it can be logged
/// or returned (`BUDGET-PLAID-TOKEN-VAULT-1`: the key never reaches a log/error).
/// `reqwest` errors should not contain the key (it rides in a header, not the
/// URL), but a redaction pass is cheap insurance against any future carrier.
#[must_use]
pub(crate) fn redact(message: &str, secret: &str) -> String {
    if secret.is_empty() {
        return message.to_owned();
    }
    message.replace(secret, "***")
}

/// Extract a short, redacted diagnostic message from a non-2xx Gemini JSON
/// error payload (`{"error": {"message": "..."}}`) for server-side logs only.
#[must_use]
pub(crate) fn summarize_gemini_error(raw_body: &str, secret: &str) -> String {
    serde_json::from_str::<serde_json::Value>(raw_body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message"))
                .and_then(serde_json::Value::as_str)
                .map(|msg| redact(msg, secret))
        })
        .unwrap_or_else(|| redact(raw_body, secret).chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use budget_domain::ids::{PositionId, UserId};
    use budget_domain::money::Money;
    use budget_domain::portfolio::{
        ClaimSubject, NetWorth, Position, PriceQuote, PricedPosition, Ticker,
    };
    use chrono::{TimeZone, Utc};

    /// A captured-shape Gemini `generateContent` response (the JSON-in-text
    /// variant): the structured payload rides as a JSON string in
    /// `candidates[0].content.parts[0].text`, alongside `finishReason` +
    /// `usageMetadata`. This is the real wire shape the parse path must handle.
    const CAPTURED_RESPONSE: &str = include_str!("fixtures/gemini_captured_response.json");

    fn fixed_snapshot() -> PortfolioSnapshot {
        let captured_at = Utc.with_ymd_and_hms(2026, 6, 11, 12, 0, 0).unwrap();
        let position = Position {
            id: PositionId::new(
                uuid::Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap(),
            ),
            user_id: UserId::new(
                uuid::Uuid::parse_str("00000000-0000-0000-0000-000000000002").unwrap(),
            ),
            ticker: Ticker::try_new("AAPL").unwrap(),
            account_label: "Brokerage".to_owned(),
            account_type: budget_domain::enums::AccountType::Investment,
            shares: rust_decimal::Decimal::new(10, 0),
            cost_basis: Some(Money::from_minor(150_000)),
            drip_enabled: false,
            baseline_as_of: captured_at,
            created_at: captured_at,
            updated_at: captured_at,
        };
        let priced = PricedPosition {
            position,
            quote: Some(PriceQuote {
                price: Money::from_minor(18_000),
                provenance: PriceProvenance::Market {
                    source: "finnhub".to_owned(),
                },
                as_of: captured_at,
                daily_change: None,
                daily_change_pct: None,
            }),
            market_value: Some(Money::from_minor(180_000)),
            share_provenance: budget_domain::portfolio::ShareProvenance::Uploaded,
        };
        PortfolioSnapshot {
            user_id: UserId::new(
                uuid::Uuid::parse_str("00000000-0000-0000-0000-000000000002").unwrap(),
            ),
            positions: vec![priced],
            cash_balances: vec![],
            buffer_total: Money::from_minor(500_000),
            net_worth: NetWorth {
                total_cash: Money::from_minor(600_000),
                total_positions: Money::from_minor(180_000),
                liabilities: Money::ZERO,
                total: Money::from_minor(780_000),
            },
            total_invested: Money::from_minor(180_000),
            captured_at,
            market_news: Vec::new(),
            goals: None,
            review_kind: budget_domain::portfolio::ReviewKind::Recommendations,
            news: Vec::new(),
        }
    }

    #[test]
    fn parses_a_captured_real_shaped_response() {
        // The fixture decodes through the same GeminiResponse + parse_advisor_response
        // path the live adapter uses (ORCH-NEW-PATH-TESTS-1).
        let envelope: GeminiResponse = serde_json::from_str(CAPTURED_RESPONSE).unwrap();
        let out = parse_advisor_response(envelope).unwrap();
        assert_eq!(out.finish_reason, Some("STOP".to_owned()));
        assert_eq!(out.prompt_tokens, Some(742));
        assert_eq!(out.completion_tokens, Some(118));
        assert_eq!(out.recommendations.len(), 1);
        let claim = &out.recommendations[0].claims[0];
        assert_eq!(
            claim.subject,
            ClaimSubject::Position {
                ticker: Ticker::try_new("AAPL").unwrap()
            }
        );
        assert_eq!(claim.cited_value, Money::from_minor(180_000));
    }

    #[test]
    fn prompt_hash_is_deterministic_for_a_fixed_prompt() {
        // The hash is a pure function of the prompt bytes: same input -> same hash,
        // and it is the sha256 hex of those exact bytes.
        let fixed = "the exact rendered prompt bytes";
        let a = sha256_hex(fixed);
        let b = sha256_hex(fixed);
        assert_eq!(a, b, "sha256 is deterministic");
        assert_eq!(a.len(), 64, "sha256 hex is 64 chars");
        // Known-answer: sha256("") is the well-known empty digest.
        assert_eq!(
            sha256_hex(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn with_goals_the_prompt_asks_the_fixed_questions_last() {
        use budget_domain::review_goals::ReviewGoals;
        let mut snap = fixed_snapshot();
        let plain = GeminiAdvisor::render_prompt(&snap);
        assert!(plain.contains("Produce concise, actionable recommendations."));
        assert!(!plain.contains("ANSWER THESE QUESTIONS"));

        snap.goals = Some(ReviewGoals {
            base_year: Some(2026),
            retirement_ages: vec![55],
            after_tax: false,
            figures: vec![],
            not_computed: vec![],
            access: vec![],
            estimated_accounts: vec![],
            not_investment_accounts: vec![],
            accounts_without_value: vec![],
            other_income: vec![],
        });
        let p = GeminiAdvisor::render_prompt(&snap);
        assert!(!p.contains("Produce concise, actionable recommendations."));
        assert!(p.contains("Answer the owner's questions listed at the end"));
        let market = p.find("=== MARKET CONTEXT").unwrap();
        let goals = p.find("=== OWNER'S GOALS AND PROJECTIONS ===").unwrap();
        let questions = p.find("2. \"On track to retire at 55?\"").unwrap();
        assert!(market < goals && goals < questions);
        assert_ne!(sha256_hex(&plain), sha256_hex(&p));
    }

    #[test]
    fn a_market_summary_review_asks_only_for_the_summary() {
        let mut snap = fixed_snapshot();
        snap.review_kind = budget_domain::portfolio::ReviewKind::MarketSummary;
        let p = GeminiAdvisor::render_prompt(&snap);
        assert!(p.contains("Summarize today's market"));
        assert!(!p.contains("Produce concise, actionable recommendations."));
        assert!(!p.contains("ANSWER THESE QUESTIONS"));
        let market = p.find("=== MARKET CONTEXT").unwrap();
        let ask = p.find("=== WRITE TODAY'S MARKET SUMMARY ===").unwrap();
        assert!(market < ask);
    }

    #[test]
    fn render_prompt_is_deterministic_for_a_fixed_snapshot() {
        // The advisor renders a stable prompt (no now(), no map iteration), so the
        // prompt_hash is reproducible across calls with the same snapshot.
        let snap = fixed_snapshot();
        let a = GeminiAdvisor::render_prompt(&snap);
        let b = GeminiAdvisor::render_prompt(&snap);
        assert_eq!(a, b);
        // The cited ground-truth figures appear verbatim in the prompt so the
        // model can cite them.
        assert!(a.contains("AAPL"));
        assert!(a.contains("1800.00"), "AAPL market value is in the prompt");
        assert!(
            a.contains("5000.00"),
            "the reserved buffer is in the prompt"
        );
    }

    #[test]
    fn the_prompt_lists_news_as_non_citable_context_per_holding() {
        let mut snap = fixed_snapshot();
        let bare = GeminiAdvisor::render_prompt(&snap);
        assert!(bare.contains("=== MARKET CONTEXT (not citable) ==="));
        assert!(bare.contains("(no news found)"));

        snap.news = vec![budget_domain::market_news::NewsItem {
            ticker: Ticker::try_new("AAPL").unwrap(),
            id: "144470786".to_owned(),
            headline: "AAPL slips on supplier report".to_owned(),
            summary: "Shares fell 2%.".to_owned(),
            source: "Reuters".to_owned(),
            url: "https://example.test/a".to_owned(),
            published_at: Utc.with_ymd_and_hms(2026, 12, 9, 15, 0, 0).unwrap(),
        }];
        let with_news = GeminiAdvisor::render_prompt(&snap);
        assert!(with_news.contains("[news:144470786]"));
        assert!(with_news.contains("Reuters: AAPL slips on supplier report"));
        assert!(with_news.contains("never guess a reason"));
        assert!(with_news.contains("-- market-wide news --"));
        snap.market_news = vec![budget_domain::market_news::MarketHeadline {
            id: "77".to_owned(),
            headline: "Fed holds rates".to_owned(),
            summary: String::new(),
            source: "CNBC".to_owned(),
            url: "https://example.test/m".to_owned(),
            published_at: Utc.with_ymd_and_hms(2026, 12, 9, 21, 0, 0).unwrap(),
        }];
        let with_market = GeminiAdvisor::render_prompt(&snap);
        assert!(with_market.contains("[market:77]"));
        assert!(with_market.contains("POSSIBLE cause"));
        assert_eq!(
            with_market,
            GeminiAdvisor::render_prompt(&snap),
            "deterministic"
        );
    }

    #[test]
    fn response_schema_pins_the_subject_and_confidence_enums() {
        // §0.5: the subject `type` enum and the confidence enum are the single
        // place the wire and domain vocabularies meet; a drift here would silently
        // diverge from wire.rs's mapping.
        let schema = GeminiAdvisor::response_schema();
        let subject_enum = &schema["properties"]["recommendations"]["items"]["properties"]["claims"]
            ["items"]["properties"]["subject"]["properties"]["type"]["enum"];
        assert_eq!(
            subject_enum,
            &serde_json::json!(["position", "buffer", "net_worth", "cost_basis_gain"])
        );
        let confidence_enum =
            &schema["properties"]["recommendations"]["items"]["properties"]["confidence"]["enum"];
        assert_eq!(
            confidence_enum,
            &serde_json::json!(["high", "medium", "low"])
        );
    }

    /// Backlog item 26 regression: one 503 used to fail the whole review
    /// (seen in prod 2026-12-11, three times in a row on gemini-4-hydrogen).
    #[tokio::test]
    async fn a_busy_model_falls_back_and_the_output_names_who_answered() {
        use super::super::gemini_http::{RetryPolicy, tests::fake_gemini};
        use crate::InMemorySecretVault;

        let vault = Arc::new(InMemorySecretVault::new());
        vault
            .set_secret(GEMINI_API_KEY_SECRET, "TEST-KEY-not-real")
            .await
            .unwrap();
        let allowed = vec!["big".to_owned(), "mid".to_owned(), "lite".to_owned()];

        // Busy once, then answers: same model, no fallback recorded.
        let fake = fake_gemini(vec![(503, "{}"), (200, CAPTURED_RESPONSE)]).await;
        let advisor = GeminiAdvisor::new(vault.clone(), "big".to_owned())
            .with_fallbacks(&allowed)
            .with_endpoint(&fake.base, RetryPolicy::immediate(1));
        let out = advisor.recommend(&fixed_snapshot()).await.unwrap();
        assert_eq!(out.answered_by, None);
        assert_eq!(out.recommendations.len(), 1);
        assert!(!out.prompt_hash.is_empty());

        // Busy through its retry: "mid" writes it.
        let fake = fake_gemini(vec![(503, "{}"), (503, "{}"), (200, CAPTURED_RESPONSE)]).await;
        let advisor = GeminiAdvisor::new(vault.clone(), "big".to_owned())
            .with_fallbacks(&allowed)
            .with_endpoint(&fake.base, RetryPolicy::immediate(1));
        let out = advisor.recommend(&fixed_snapshot()).await.unwrap();
        assert_eq!(out.answered_by.as_deref(), Some("mid"));
        assert_eq!(advisor.model_id(), "big", "the chosen model is unchanged");

        // The last model has nothing below it to fall back to.
        let fake = fake_gemini(vec![(503, "{}"); 2]).await;
        let advisor = GeminiAdvisor::new(vault, "lite".to_owned())
            .with_fallbacks(&allowed)
            .with_endpoint(&fake.base, RetryPolicy::immediate(1));
        let err = advisor.recommend(&fixed_snapshot()).await.unwrap_err();
        assert!(matches!(err, AdvisorError::Unavailable(_)), "{err:?}");
    }

    #[test]
    fn redact_strips_the_key_from_an_error_string() {
        let msg = "request to ...?key=SECRET123 failed";
        assert_eq!(redact(msg, "SECRET123"), "request to ...?key=*** failed");
        // An empty secret is a no-op (the vault could not be reached at all).
        assert_eq!(redact(msg, ""), msg);
    }

    #[test]
    fn summarize_gemini_error_extracts_json_truncates_raw_and_redacts_secret() {
        let json_body = r#"{"error":{"code":404,"message":"Model not found for key SECRET999"}}"#;
        assert_eq!(
            summarize_gemini_error(json_body, "SECRET999"),
            "Model not found for key ***"
        );

        // Non-JSON body truncates to 200 chars and still redacts secret.
        let long_raw = format!("HTML error SECRET999 {}", "x".repeat(250));
        let summary = summarize_gemini_error(&long_raw, "SECRET999");
        assert!(!summary.contains("SECRET999"));
        assert!(summary.contains("***"));
        assert!(summary.chars().count() <= 200);
    }
}
