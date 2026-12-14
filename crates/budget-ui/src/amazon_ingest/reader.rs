//! How a forwarded email's text is read: the seam between the worker and the
//! AI (`docs/AMAZON_EMAIL_INGEST.md`). The worker only sees [`EmailReader`], so
//! tests can stall or fail the read without a network.

use std::sync::Arc;

use async_trait::async_trait;

use budget_domain::auth::SecretVault;
use budget_domain::inbound_email::AmazonEmail;
use budget_infrastructure::advisor::amazon_email::{EmailToRead, read_offline, read_with_gemini};

/// Reads one email into what it says. An `Err` is a transient failure (the AI
/// is busy, the network is down): the worker tries again later.
#[async_trait]
pub trait EmailReader: Send + Sync {
    /// Read `email`.
    ///
    /// # Errors
    /// A message when the email could not be read this time.
    async fn read(&self, email: &EmailToRead<'_>) -> Result<AmazonEmail, String>;
}

/// `AI_MODE=mock`: the offline reader, no network.
pub struct OfflineReader;

#[async_trait]
impl EmailReader for OfflineReader {
    async fn read(&self, email: &EmailToRead<'_>) -> Result<AmazonEmail, String> {
        Ok(read_offline(email))
    }
}

/// Gemini through `vault`, trying `models` in order.
pub struct GeminiReader {
    /// Holds `gemini-api-key`.
    pub vault: Arc<dyn SecretVault>,
    /// Allowed model ids (`GEMINI_MODEL_IDS`).
    pub models: Vec<String>,
}

#[async_trait]
impl EmailReader for GeminiReader {
    async fn read(&self, email: &EmailToRead<'_>) -> Result<AmazonEmail, String> {
        read_with_gemini(self.vault.as_ref(), &self.models, email)
            .await
            .map_err(|e| e.to_string())
    }
}
