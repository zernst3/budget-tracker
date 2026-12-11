//! Google's Gemini model list (`GET /v1beta/models`, backlog item 29).
//!
//! Checked 2026-12-11 (`ORCH-TRAINING-CUTOFF-1`;
//! aistudio.google.com/api-reference/models/list-models): each model has
//! `name` ("models/{id}"), `displayName` and `supportedGenerationMethods`,
//! paged by `pageSize` / `pageToken` / `nextPageToken`. There is no tier,
//! stability or date field, so this only reports what is offered.
//!
//! The key rides only in the `x-goog-api-key` header (never the URL) and is
//! redacted from every error (`BUDGET-PLAID-TOKEN-VAULT-1`).

use serde::Deserialize;

use budget_domain::ai_models::CatalogModel;
use budget_domain::auth::SecretVault;
use budget_domain::portfolio::AdvisorError;

use super::gemini::{GEMINI_API_KEY_SECRET, redact};

/// At most this many pages are read (1000 models a page is far more than
/// Google lists today; the cap only stops a runaway token loop).
const MAX_PAGES: usize = 5;

#[derive(Debug, Deserialize)]
struct ListResponse {
    #[serde(default)]
    models: Vec<WireModel>,
    #[serde(default, rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireModel {
    #[serde(default)]
    name: String,
    #[serde(default, rename = "displayName")]
    display_name: String,
    #[serde(default, rename = "supportedGenerationMethods")]
    methods: Vec<String>,
}

/// Every model the key can see, sorted by id.
///
/// # Errors
/// [`AdvisorError::SecretVault`] without a key; [`AdvisorError::Api`] /
/// [`AdvisorError::Unavailable`] on an HTTP or transport failure;
/// [`AdvisorError::Parse`] on an unexpected body.
pub async fn list_gemini_models(
    vault: &dyn SecretVault,
) -> Result<Vec<CatalogModel>, AdvisorError> {
    let api_key = vault
        .get_secret(GEMINI_API_KEY_SECRET)
        .await
        .map_err(|e| AdvisorError::SecretVault(e.to_string()))?;
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| AdvisorError::Unavailable(format!("http client init failed: {e}")))?;
    list_from(&http, &super::gemini_http::api_base(), api_key.as_str()).await
}

async fn list_from(
    http: &reqwest::Client,
    base: &str,
    api_key: &str,
) -> Result<Vec<CatalogModel>, AdvisorError> {
    let mut out: Vec<CatalogModel> = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut params = vec![("pageSize", "1000")];
        if let Some(t) = &token {
            params.push(("pageToken", t.as_str()));
        }
        let url = reqwest::Url::parse_with_params(base, &params)
            .map_err(|e| AdvisorError::Api(format!("gemini model list url: {e}")))?;
        let response = http
            .get(url)
            .header("x-goog-api-key", api_key)
            .send()
            .await
            .map_err(|e| AdvisorError::Unavailable(redact(&e.to_string(), api_key)))?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(AdvisorError::Api(format!(
                "gemini model list http {status}"
            )));
        }
        let page: ListResponse = serde_json::from_str(&body)
            .map_err(|e| AdvisorError::Parse(format!("gemini model list decode: {e}")))?;
        out.extend(page.models.into_iter().map(|m| CatalogModel {
            id: m.name.trim_start_matches("models/").to_owned(),
            display_name: m.display_name,
            generate_content: m.methods.iter().any(|x| x == "generateContent"),
        }));
        match page.next_page_token.filter(|t| !t.is_empty()) {
            Some(t) => token = Some(t),
            None => break,
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out.dedup_by(|a, b| a.id == b.id);
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::advisor::gemini_http::tests::fake_gemini;

    #[tokio::test]
    async fn reads_every_page_and_strips_the_models_prefix() {
        let page1 = r#"{"models":[{"name":"models/gemini-4-carbon","displayName":"Gemini 4 Carbon","supportedGenerationMethods":["generateContent","countTokens"]}],"nextPageToken":"p2"}"#;
        let page2 = r#"{"models":[{"name":"models/gemini-embedding-2","displayName":"Embedding","supportedGenerationMethods":["embedContent"]}]}"#;
        let fake = fake_gemini(vec![(200, page1), (200, page2)]).await;
        let models = list_from(&reqwest::Client::new(), &fake.base, "TEST-KEY-not-real")
            .await
            .unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-4-carbon");
        assert!(models[0].generate_content);
        assert!(!models[1].generate_content);
        assert_eq!(fake.paths.lock().unwrap().len(), 2, "both pages were read");
    }

    #[tokio::test]
    async fn an_error_status_is_an_api_error_without_the_key() {
        let fake = fake_gemini(vec![(403, "{}")]).await;
        let err = list_from(&reqwest::Client::new(), &fake.base, "TEST-KEY-not-real")
            .await
            .unwrap_err();
        assert!(
            matches!(err, AdvisorError::Api(ref m) if !m.contains("TEST-KEY")),
            "{err:?}"
        );
    }
}
