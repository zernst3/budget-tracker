//! Investment-advisor adapters for AI Portfolio Insights
//! (`docs/AI_FEATURE_DESIGN.md §Phase 4`).
//!
//! - [`wire`] — the Gemini wire DTOs + `parse_advisor_response`, the single
//!   wire→domain boundary (§0.3/§0.5). `pub(crate)`: never crosses the crate
//!   surface (the domain types do).
//! - [`mock`] — [`MockInvestmentAdvisor`], the fixture-driven advisor that parses
//!   captured Gemini-shaped JSON through the SAME `parse_advisor_response` path
//!   the real (Phase-6) adapter will. The whole reconciliation firewall is proven
//!   against this mock before any real Gemini byte.
//!
//! - [`gemini`] — the real [`GeminiAdvisor`] HTTP adapter (Phase 6): builds the
//!   grounding prompt, calls Google's Generative Language `generateContent`
//!   endpoint with the §0.5 `responseSchema`, hashes the prompt, and parses the
//!   response through the SAME `parse_advisor_response` path the mock uses.
//! - [`triage`] — [`GeminiTriageSuggester`] + deterministic offline heuristic
//!   for pending-inbox auto-fill suggestions (never mutates DB state).
//! - [`assistant`] — [`GeminiBudgetAssistant`] + deterministic offline parser
//!   for natural-language Propose -> Confirm budget actions.

pub mod amazon_email;
pub mod assistant;
pub mod gemini;
pub mod gemini_http;
pub mod goals_prompt;
pub mod market_summary_prompt;
pub mod mock;
pub mod model_catalog;
pub mod trade_intake;
pub mod triage;
pub mod web_research;
pub(crate) mod wire;

pub use assistant::{
    AssistantAction, AssistantContext, AssistantProposal, AssistantTxnRef, GeminiBudgetAssistant,
    PendingPlaceholderItem, propose_budget_action_heuristic,
};
pub use gemini::{GEMINI_API_KEY_SECRET, GeminiAdvisor};
pub use gemini_http::{GEMINI_API_BASE_URL_ENV, GeminiAnswer, RetryPolicy, fallback_chain};
pub use mock::{MOCK_MODEL_ID, MockInvestmentAdvisor, MockMode};
pub use trade_intake::{
    GeminiTradeIntake, ParsedTradeAction, TradeConfirmationProposal, TradeEventKind,
    parse_gemini_trade_response, parse_trade_confirmation_heuristic,
};
pub use triage::{
    GeminiTriageSuggester, SuggestedTreatment, TriageLearnedExample, TriagePendingMatch,
    TriagePromptCategory, TriagePromptFund, TriagePromptOpenPending, TriagePromptRow,
    TriageSuggestion, TriageSuggestionBatch, normalize_merchant_key, suggest_triage_heuristic,
    suggest_triage_heuristic_with_history, validate_pending_matches,
};
pub use web_research::{
    GeminiWebResearch, HoldingMove, MAX_RESEARCHED_MOVES, WebResearch, WebSource,
};

/// POST a JSON request to one model's `generateContent`, retrying a busy model
/// with backoff ([`gemini_http::RetryPolicy::interactive`]). Returns the raw
/// response body.
///
/// # Errors
/// See [`gemini_http::post_generate`].
pub(crate) async fn post_gemini_json_with_retry(
    http: &reqwest::Client,
    api_key: &str,
    model_id: &str,
    op_label: &str,
    body: &serde_json::Value,
) -> Result<String, budget_domain::portfolio::AdvisorError> {
    gemini_http::post_generate(
        http,
        &gemini_http::api_base(),
        api_key,
        &[model_id.to_owned()],
        op_label,
        body,
        &gemini_http::RetryPolicy::interactive(),
    )
    .await
    .map(|answer| answer.body)
}

/// The rule every AI call in the app carries as its system instruction, ahead of
/// anything else (Zach, 2026-12-08: "it is critical that it does NOT make up
/// information at all. If it doesn't know something, it should say it, not make
/// assumptions."). One definition so no call site can drift; the
/// `every_gemini_call_carries_the_no_fabrication_rule` test fails if a new
/// `generateContent` call site leaves it out.
pub const NO_FABRICATION_RULE: &str = "CRITICAL RULE, above every other instruction: \
never make up information. Use only the facts given in this request: the user's data, \
the documentation or context provided, and the instructions. If something you need is \
not there, say plainly that you do not know or that the information is not available. \
Do not guess, assume, or fill gaps with plausible-sounding details. Never invent \
features, buttons, pages, settings, numbers, dates, accounts, merchants, tickers, \
prices, or rules. When you are asked to suggest or classify something, base it only on \
the given facts and say when you are unsure. When a field cannot be determined from the \
given facts, leave it empty or null (or use the schema's unknown option) instead of \
inventing a value, and say what is missing.";

/// `system` with [`NO_FABRICATION_RULE`] placed before it.
#[must_use]
pub fn with_no_fabrication_rule(system: &str) -> String {
    if system.trim().is_empty() {
        NO_FABRICATION_RULE.to_owned()
    } else {
        format!("{NO_FABRICATION_RULE}\n\n{system}")
    }
}

/// Call Gemini's `generateContent` endpoint with JSON output, retrying on
/// transient `429`/`5xx` errors and automatically falling back across `models`.
///
/// Keeps HTTP transport (`reqwest`) inside `budget-infrastructure`
/// (`ARCH-STRICT-LAYERING-1`) so UI server functions never depend on `reqwest`.
///
/// # Errors
/// Returns [`budget_domain::portfolio::AdvisorError`] if the API key is missing,
/// `models` is empty, or every allow-listed model fails.
pub async fn generate_gemini_json(
    vault: &dyn budget_domain::auth::SecretVault,
    models: &[String],
    op_label: &str,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<(String, String), budget_domain::portfolio::AdvisorError> {
    use budget_domain::portfolio::AdvisorError;

    if models.is_empty() {
        return Err(AdvisorError::Unavailable(
            "no Gemini models configured in GEMINI_MODEL_IDS".to_owned(),
        ));
    }

    let api_key = vault
        .get_secret("gemini-api-key")
        .await
        .map_err(|e| AdvisorError::Unavailable(format!("gemini-api-key unavailable: {e}")))?;

    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(35))
        .build()
        .map_err(|e| AdvisorError::Unavailable(format!("http client init failed: {e}")))?;

    let body = serde_json::json!({
        "system_instruction": {
            "parts": [{ "text": with_no_fabrication_rule(system_prompt) }]
        },
        "contents": [{
            "role": "user",
            "parts": [{ "text": user_prompt }]
        }],
        // No `temperature`: Google's troubleshooting page (checked 2026-12-11)
        // says Gemini 3.6+ and 4 warn on temperature/top_p/top_k and will
        // eventually reject them with 400.
        "generationConfig": {
            "responseMimeType": "application/json"
        }
    });

    let answer = gemini_http::post_generate(
        &http,
        &gemini_http::api_base(),
        api_key.as_str(),
        models,
        op_label,
        &body,
        &gemini_http::RetryPolicy::interactive(),
    )
    .await?;
    let envelope: serde_json::Value = serde_json::from_str(&answer.body)
        .map_err(|e| AdvisorError::Parse(format!("gemini envelope json: {e}")))?;
    let text = envelope["candidates"][0]["content"]["parts"][0]["text"]
        .as_str()
        .ok_or_else(|| {
            AdvisorError::Parse(
                "gemini response missing candidates[0].content.parts[0].text".to_owned(),
            )
        })?
        .to_owned();
    Ok((answer.model_id, text))
}

#[cfg(test)]
mod sampling_param_tests {
    /// Google is retiring `temperature`/`topP`/`topK` on Gemini 3.6+ and 4
    /// (they will return 400); no request body in the crate may set them.
    #[test]
    fn no_request_sets_deprecated_sampling_parameters() {
        for (name, source) in super::no_fabrication_tests::SOURCES {
            for param in [
                "\"temperature\"",
                "\"topP\"",
                "\"topK\"",
                "\"top_p\"",
                "\"top_k\"",
            ] {
                assert!(!source.contains(param), "{name} sends {param}");
            }
        }
    }
}

#[cfg(test)]
mod no_fabrication_tests {
    //! Structural guard (like the `CATEGORY_SPENT_SQL` test): every source file
    //! that builds a Gemini `generateContent` request must send
    //! [`super::NO_FABRICATION_RULE`]. A live call cannot be exercised offline, so
    //! the honest unit-level check is the source text itself. Since backlog
    //! item 26 every request goes through `gemini_http::post_generate`, which
    //! also refuses at run time a body whose system instruction lacks the rule.

    pub(super) const SOURCES: &[(&str, &str)] = &[
        ("mod.rs", include_str!("mod.rs")),
        ("amazon_email.rs", include_str!("amazon_email.rs")),
        ("assistant.rs", include_str!("assistant.rs")),
        ("gemini.rs", include_str!("gemini.rs")),
        ("gemini_http.rs", include_str!("gemini_http.rs")),
        ("trade_intake.rs", include_str!("trade_intake.rs")),
        ("triage.rs", include_str!("triage.rs")),
        ("web_research.rs", include_str!("web_research.rs")),
    ];

    #[test]
    fn every_gemini_call_carries_the_no_fabrication_rule() {
        for (name, source) in SOURCES {
            // Every request URL in the crate ends `...:generateContent"`.
            if !source.contains(":generateContent\"") {
                continue;
            }
            assert!(
                source.contains("NO_FABRICATION_RULE")
                    || source.contains("with_no_fabrication_rule"),
                "{name} calls Gemini without the no-fabrication rule"
            );
        }
    }

    #[test]
    fn the_rule_leads_every_system_instruction() {
        let combined = super::with_no_fabrication_rule("Answer from the guide.");
        assert!(combined.starts_with(super::NO_FABRICATION_RULE));
        assert!(combined.ends_with("Answer from the guide."));
        assert_eq!(
            super::with_no_fabrication_rule("  "),
            super::NO_FABRICATION_RULE
        );
        assert!(super::NO_FABRICATION_RULE.contains("never make up information"));
        assert!(super::NO_FABRICATION_RULE.contains("you do not know"));
    }
}
