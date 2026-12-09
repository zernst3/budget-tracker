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

pub mod assistant;
pub mod gemini;
pub mod mock;
pub mod trade_intake;
pub mod triage;
pub(crate) mod wire;

pub use assistant::{
    AssistantAction, AssistantContext, AssistantProposal, AssistantTxnRef, GeminiBudgetAssistant,
    PendingPlaceholderItem, propose_budget_action_heuristic,
};
pub use gemini::{GEMINI_API_KEY_SECRET, GeminiAdvisor};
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

/// Whether a Gemini HTTP status code represents a transient overload/outage
/// that should be retried (and, if exhausted, fall back to another allow-listed
/// model).
#[must_use]
pub(crate) const fn is_transient_gemini_status(status: reqwest::StatusCode) -> bool {
    matches!(
        status,
        reqwest::StatusCode::TOO_MANY_REQUESTS
            | reqwest::StatusCode::INTERNAL_SERVER_ERROR
            | reqwest::StatusCode::BAD_GATEWAY
            | reqwest::StatusCode::SERVICE_UNAVAILABLE
            | reqwest::StatusCode::GATEWAY_TIMEOUT
    )
}

/// POST a JSON request to Gemini `generateContent` with bounded retry/backoff
/// on transient `429`/`5xx` and transport errors. Maps `429` to
/// [`budget_domain::portfolio::AdvisorError::RateLimited`] and `5xx` to
/// [`budget_domain::portfolio::AdvisorError::Unavailable`] so callers can
/// transparently fall back to another allow-listed Gemini model.
pub(crate) async fn post_gemini_json_with_retry(
    http: &reqwest::Client,
    url: &str,
    api_key: &str,
    model_id: &str,
    op_label: &str,
    body: &serde_json::Value,
) -> Result<String, budget_domain::portfolio::AdvisorError> {
    use std::time::Duration;

    use budget_domain::portfolio::AdvisorError;

    const RETRY_DELAYS_MS: [u64; 2] = [600, 1_500];

    let mut attempt: usize = 0;
    loop {
        let send_res = http
            .post(url)
            .header("x-goog-api-key", api_key)
            .json(body)
            .send()
            .await;

        let err = match send_res {
            Ok(response) => {
                let status = response.status();
                if status.is_success() {
                    return response
                        .text()
                        .await
                        .map_err(|e| AdvisorError::Api(redact_key(&e.to_string(), api_key)));
                }
                let err_body = response.text().await.unwrap_or_default();
                let detail = summarize_error_body(&err_body, api_key);
                tracing::warn!(
                    %status,
                    model = %model_id,
                    op = %op_label,
                    attempt = attempt + 1,
                    %detail,
                    "gemini http error"
                );
                if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    AdvisorError::RateLimited(format!("gemini http {status}"))
                } else if is_transient_gemini_status(status) {
                    AdvisorError::Unavailable(format!("gemini http {status}"))
                } else {
                    return Err(AdvisorError::Api(format!("gemini http {status}")));
                }
            }
            Err(e) => {
                let msg = redact_key(&e.to_string(), api_key);
                tracing::warn!(
                    model = %model_id,
                    op = %op_label,
                    attempt = attempt + 1,
                    error = %msg,
                    "gemini transport error"
                );
                AdvisorError::Unavailable(msg)
            }
        };

        if let Some(&delay_ms) = RETRY_DELAYS_MS.get(attempt) {
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        } else {
            return Err(err);
        }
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
            "parts": [{ "text": system_prompt }]
        },
        "contents": [{
            "role": "user",
            "parts": [{ "text": user_prompt }]
        }],
        "generationConfig": {
            "temperature": 0.1,
            "responseMimeType": "application/json"
        }
    });

    let mut last_err = AdvisorError::Unavailable("no Gemini model attempted".to_owned());
    for model_id in models {
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{model_id}:generateContent"
        );
        match post_gemini_json_with_retry(&http, &url, api_key.as_str(), model_id, op_label, &body)
            .await
        {
            Ok(raw_body) => {
                let envelope: serde_json::Value = serde_json::from_str(&raw_body)
                    .map_err(|e| AdvisorError::Parse(format!("gemini envelope json: {e}")))?;
                let text = envelope["candidates"][0]["content"]["parts"][0]["text"]
                    .as_str()
                    .ok_or_else(|| {
                        AdvisorError::Parse(
                            "gemini response missing candidates[0].content.parts[0].text"
                                .to_owned(),
                        )
                    })?
                    .to_owned();
                return Ok((model_id.clone(), text));
            }
            Err(e @ (AdvisorError::RateLimited(_) | AdvisorError::Unavailable(_))) => {
                last_err = e;
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err)
}

fn redact_key(raw: &str, api_key: &str) -> String {
    if api_key.is_empty() {
        raw.to_owned()
    } else {
        raw.replace(api_key, "[REDACTED]")
    }
}

fn summarize_error_body(raw_body: &str, api_key: &str) -> String {
    let snippet: String = raw_body.chars().take(240).collect();
    redact_key(&snippet, api_key)
}

#[cfg(test)]
mod retry_tests {
    use reqwest::StatusCode;

    use super::is_transient_gemini_status;

    #[test]
    fn transient_gemini_status_classifies_503_and_429_as_retryable_and_4xx_as_permanent() {
        assert!(is_transient_gemini_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(is_transient_gemini_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_transient_gemini_status(StatusCode::BAD_GATEWAY));
        assert!(is_transient_gemini_status(StatusCode::GATEWAY_TIMEOUT));
        assert!(is_transient_gemini_status(
            StatusCode::INTERNAL_SERVER_ERROR
        ));

        assert!(!is_transient_gemini_status(StatusCode::BAD_REQUEST));
        assert!(!is_transient_gemini_status(StatusCode::UNAUTHORIZED));
        assert!(!is_transient_gemini_status(StatusCode::FORBIDDEN));
        assert!(!is_transient_gemini_status(StatusCode::NOT_FOUND));
    }
}
