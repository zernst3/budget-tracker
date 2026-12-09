//! Local-development environment-backed [`SecretVault`] adapter.
//!
//! Selected ONLY by the explicit `AI_MODE=local` opt-in at the `budget-ui`
//! wiring seam so the app can run locally against the real Gemini Developer API
//! (and optional Finnhub/Tiingo feeds) using a `.env` file with zero Azure Key
//! Vault cost.
//!
//! ## Safety invariants (`BUDGET-PLAID-TOKEN-VAULT-1`, `ORCH-CONTEXT-OVERRIDE-1`)
//!
//! - **Read-only:** [`SecretVault::set_secret`] unconditionally returns an error.
//! - **Plaid secrets are forbidden:** any secret name starting with `"plaid-"`
//!   (case-insensitive) is rejected mechanically on both `get_secret` and
//!   `set_secret`, ensuring Plaid access tokens can never be backed by env vars.
//! - **No secret leakage:** returned errors name only the secret/env key, never
//!   the secret value.

use std::collections::HashMap;

use async_trait::async_trait;
use budget_domain::auth::{AuthError, SecretVault};

/// Environment-variable-backed [`SecretVault`] for local-only AI/market dev.
///
/// Maps kebab-case vault secret names to `UPPER_SNAKE_CASE` environment
/// variables (e.g. `"gemini-api-key"` -> `GEMINI_API_KEY`,
/// `"finnhub-api-key"` -> `FINNHUB_API_KEY`,
/// `"tiingo-api-key"` -> `TIINGO_API_KEY`).
#[derive(Debug, Clone)]
pub struct EnvSecretVault {
    vars: HashMap<String, String>,
}

impl EnvSecretVault {
    /// Snapshot the current process environment into a read-only local vault.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            vars: std::env::vars().collect(),
        }
    }

    /// Build from an explicit key-value map (pure; used by unit tests without
    /// mutating process environment).
    #[must_use]
    pub fn from_map(vars: HashMap<String, String>) -> Self {
        Self { vars }
    }

    /// Map a kebab-case vault secret name to its `UPPER_SNAKE_CASE` env var.
    #[must_use]
    pub fn env_var_name(secret_name: &str) -> String {
        secret_name.trim().replace('-', "_").to_ascii_uppercase()
    }

    /// Mechanically block Plaid secrets from ever using the local env vault
    /// (`BUDGET-PLAID-TOKEN-VAULT-1`).
    fn is_forbidden_secret(secret_name: &str) -> bool {
        let lower = secret_name.trim().to_ascii_lowercase();
        lower.starts_with("plaid-") || lower.starts_with("plaid_")
    }
}

#[async_trait]
impl SecretVault for EnvSecretVault {
    async fn get_secret(&self, name: &str) -> Result<String, AuthError> {
        if Self::is_forbidden_secret(name) {
            return Err(AuthError::SecretVault(format!(
                "secret '{name}' is forbidden in EnvSecretVault (BUDGET-PLAID-TOKEN-VAULT-1)"
            )));
        }
        let env_key = Self::env_var_name(name);
        match self.vars.get(&env_key) {
            Some(val) if !val.trim().is_empty() => Ok(val.trim().to_owned()),
            _ => Err(AuthError::SecretVault(format!(
                "local env var {env_key} (for secret '{name}') is not set"
            ))),
        }
    }

    async fn set_secret(&self, name: &str, _value: &str) -> Result<(), AuthError> {
        Err(AuthError::SecretVault(format!(
            "cannot write secret '{name}': EnvSecretVault is read-only (local dev only)"
        )))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[tokio::test]
    async fn resolves_gemini_and_market_keys_from_env_map() {
        let mut map = HashMap::new();
        map.insert("GEMINI_API_KEY".to_owned(), "  test-gem-key  ".to_owned());
        map.insert("FINNHUB_API_KEY".to_owned(), "test-finnhub".to_owned());
        map.insert("TIINGO_API_KEY".to_owned(), "test-tiingo".to_owned());
        let vault = EnvSecretVault::from_map(map);

        assert_eq!(
            vault.get_secret("gemini-api-key").await.unwrap(),
            "test-gem-key"
        );
        assert_eq!(
            vault.get_secret("finnhub-api-key").await.unwrap(),
            "test-finnhub"
        );
        assert_eq!(
            vault.get_secret("tiingo-api-key").await.unwrap(),
            "test-tiingo"
        );
    }

    #[tokio::test]
    async fn missing_or_blank_secret_returns_safe_error() {
        let mut map = HashMap::new();
        map.insert("GEMINI_API_KEY".to_owned(), "   ".to_owned());
        let vault = EnvSecretVault::from_map(map);

        let blank_err = vault.get_secret("gemini-api-key").await.unwrap_err();
        assert!(blank_err.to_string().contains("GEMINI_API_KEY"));

        let missing_err = vault.get_secret("finnhub-api-key").await.unwrap_err();
        assert!(missing_err.to_string().contains("FINNHUB_API_KEY"));
    }

    #[tokio::test]
    async fn forbids_plaid_secrets_even_when_present_in_env() {
        let mut map = HashMap::new();
        map.insert("PLAID_ITEM_123".to_owned(), "access-prod-secret".to_owned());
        let vault = EnvSecretVault::from_map(map);

        let err = vault.get_secret("plaid-item-123").await.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("BUDGET-PLAID-TOKEN-VAULT-1"));
        assert!(!msg.contains("access-prod-secret"));
    }

    #[tokio::test]
    async fn set_secret_is_always_rejected_and_never_leaks_value() {
        let vault = EnvSecretVault::from_map(HashMap::new());
        let err = vault
            .set_secret("gemini-api-key", "super-secret-value")
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("read-only"));
        assert!(!msg.contains("super-secret-value"));
    }
}
