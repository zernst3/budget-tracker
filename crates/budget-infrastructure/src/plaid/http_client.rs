//! The reqwest-based Plaid HTTP client (`SPEC §6`).
//!
//! Implements the domain [`PlaidApi`] port against the real Plaid REST API.
//! Three endpoints: `/link/token/create`, `/item/public_token/exchange`, and
//! `/transactions/sync`.
//!
//! ## Security invariants
//!
//! - **Transactions(+Accounts) only; Transfer NEVER enabled** (`SPEC §6`): every
//!   link-token request is run through
//!   [`LinkTokenRequest::assert_no_money_movement`] before a byte goes to Plaid,
//!   so the resulting `access_token` is physically unable to move money.
//! - **The `access_token` is never logged** (`BUDGET-PLAID-TOKEN-VAULT-1`). It is
//!   placed in the JSON body and dropped; no `tracing` line, error, or telemetry
//!   carries it. Plaid's own client-id/secret live only in [`PlaidCredentials`]
//!   and are likewise never logged.

use async_trait::async_trait;
use reqwest::Client;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use budget_domain::plaid_api::{
    AccessTokenExchange, LinkToken, LinkTokenRequest, PlaidApi, PlaidError, PlaidSyncPage,
};

use super::wire::TransactionsSyncResponse;

/// Which Plaid environment to target (`SPEC §6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaidEnvironment {
    /// `https://sandbox.plaid.com` — the free test tier (no real bank).
    Sandbox,
    /// `https://production.plaid.com` — real banks (needs Plaid approval).
    Production,
}

impl PlaidEnvironment {
    /// The base URL for this environment.
    #[must_use]
    pub const fn base_url(self) -> &'static str {
        match self {
            PlaidEnvironment::Sandbox => "https://sandbox.plaid.com",
            PlaidEnvironment::Production => "https://production.plaid.com",
        }
    }
}

/// Plaid API credentials (`SPEC §6`). The `secret` is sensitive and is never
/// logged; it is read from Key Vault at startup, not hard-coded.
#[derive(Clone)]
pub struct PlaidCredentials {
    /// The Plaid `client_id`.
    pub client_id: String,
    /// The Plaid `secret` (per-environment). Sensitive.
    pub secret: String,
}

/// The reqwest-backed [`PlaidApi`] client.
pub struct HttpPlaidApi {
    http: Client,
    credentials: PlaidCredentials,
    environment: PlaidEnvironment,
}

impl HttpPlaidApi {
    /// Build the client for `environment` with `credentials`.
    #[must_use]
    pub fn new(http: Client, credentials: PlaidCredentials, environment: PlaidEnvironment) -> Self {
        Self {
            http,
            credentials,
            environment,
        }
    }

    /// Build the client with a default `reqwest` client, so a caller that wires the
    /// service (e.g. the server-function layer) does not need a direct `reqwest`
    /// dependency. The default client uses the crate's configured TLS backend.
    #[must_use]
    pub fn with_default_client(
        credentials: PlaidCredentials,
        environment: PlaidEnvironment,
    ) -> Self {
        Self::new(Client::new(), credentials, environment)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.environment.base_url())
    }

    /// POST a JSON body to a Plaid path and deserialize the response.
    ///
    /// The Plaid `client_id` + `secret` are injected at the wire layer
    /// (`PlaidAuthEnvelope`) and never logged; the response error path carries
    /// only the HTTP status / Plaid error category (no token material).
    async fn post<B: Serialize, R: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: B,
    ) -> Result<R, PlaidError> {
        let envelope = PlaidAuthEnvelope {
            client_id: &self.credentials.client_id,
            secret: &self.credentials.secret,
            body,
        };
        let response = self
            .http
            .post(self.url(path))
            .json(&envelope)
            .send()
            .await
            .map_err(|e| PlaidError::Api(format!("{path}: transport: {}", redact(&e))))?;

        let status = response.status();
        if !status.is_success() {
            // Read the Plaid error_code/error_type if present (non-sensitive).
            let detail = response.json::<PlaidApiError>().await.map_or_else(
                |_| "unparseable error body".to_owned(),
                |e| format!("{}/{}", e.error_type, e.error_code),
            );
            return Err(PlaidError::Api(format!("{path}: {status}: {detail}")));
        }
        response
            .json::<R>()
            .await
            .map_err(|e| PlaidError::Api(format!("{path}: decode: {}", redact(&e))))
    }

    /// Fetch exact investment holdings, securities, and brokerage cash accounts
    /// via Plaid `/investments/holdings/get` (`BUDGET-MONEY-1`, read-only).
    ///
    /// # Errors
    /// [`PlaidError::Api`] on transport, auth, or `ITEM_LOGIN_REQUIRED` errors.
    pub async fn get_investments_holdings(
        &self,
        access_token: &str,
    ) -> Result<PlaidInvestmentsHoldingsResponse, PlaidError> {
        let body = AccessTokenOnlyBody { access_token };
        self.post("/investments/holdings/get", body).await
    }

    /// Fetch real-time account balances via Plaid `/accounts/balance/get`
    /// (`BUDGET-MONEY-1`, read-only).
    ///
    /// # Errors
    /// [`PlaidError::Api`] on transport, auth, or `ITEM_LOGIN_REQUIRED` errors.
    pub async fn get_accounts_balance(
        &self,
        access_token: &str,
    ) -> Result<PlaidAccountsBalanceResponse, PlaidError> {
        let body = AccessTokenOnlyBody { access_token };
        self.post("/accounts/balance/get", body).await
    }

    /// Mint a synthetic Sandbox `public_token` via `/sandbox/public_token/create`.
    ///
    /// **Hard-guarded to [`PlaidEnvironment::Sandbox`]:** refuses to run against
    /// Production so no code path can accidentally create a Production Item.
    ///
    /// # Errors
    /// [`PlaidError::Api`] if called on Production or on any Plaid API error.
    pub async fn sandbox_create_public_token(
        &self,
        institution_id: &str,
        initial_products: &[&str],
    ) -> Result<String, PlaidError> {
        if self.environment != PlaidEnvironment::Sandbox {
            return Err(PlaidError::Api(
                "sandbox_create_public_token is forbidden outside PlaidEnvironment::Sandbox"
                    .to_owned(),
            ));
        }
        let body = SandboxPublicTokenBody {
            institution_id,
            initial_products,
        };
        let resp: SandboxPublicTokenResponse =
            self.post("/sandbox/public_token/create", body).await?;
        Ok(resp.public_token)
    }

    /// Returns `true` when `err` indicates Plaid's `ITEM_LOGIN_REQUIRED`,
    /// signalling that the user should run Link **Update Mode** (0 extra Items)
    /// rather than creating a new Item.
    #[must_use]
    pub fn is_item_login_required(err: &PlaidError) -> bool {
        matches!(err, PlaidError::Api(msg) if msg.contains("ITEM_LOGIN_REQUIRED"))
    }
}

/// Exact-Decimal balances for a Plaid account (`BUDGET-MONEY-1`).
#[derive(Debug, Clone, Deserialize)]
pub struct PlaidAccountBalances {
    /// Available balance, if reported.
    #[serde(default)]
    pub available: Option<Decimal>,
    /// Current balance, if reported.
    #[serde(default)]
    pub current: Option<Decimal>,
    /// ISO-4217 currency code (e.g. `"USD"`).
    #[serde(default)]
    pub iso_currency_code: Option<String>,
}

/// Account metadata returned by `/accounts/balance/get` and `/investments/holdings/get`.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaidHoldingAccount {
    /// Plaid `account_id`.
    pub account_id: String,
    /// Display name.
    pub name: String,
    /// Official institution account name, if present.
    #[serde(default)]
    pub official_name: Option<String>,
    /// Last 2–4 digits of the account number.
    #[serde(default)]
    pub mask: Option<String>,
    /// Plaid account type (`"depository"`, `"credit"`, `"investment"`, etc.).
    #[serde(rename = "type")]
    pub account_type: String,
    /// Plaid account subtype (`"checking"`, `"savings"`, `"brokerage"`, `"401k"`, etc.).
    #[serde(default)]
    pub subtype: Option<String>,
    /// Current / available balances.
    pub balances: PlaidAccountBalances,
}

/// One investment holding returned by `/investments/holdings/get` (`BUDGET-MONEY-1`).
#[derive(Debug, Clone, Deserialize)]
pub struct PlaidWireHolding {
    /// Plaid `account_id` holding this position.
    pub account_id: String,
    /// Cross-reference into `securities`.
    pub security_id: String,
    /// Exact share/unit quantity.
    pub quantity: Decimal,
    /// Total cost basis across all shares, if reported by the institution.
    #[serde(default)]
    pub cost_basis: Option<Decimal>,
    /// Last institution-reported price per unit.
    pub institution_price: Decimal,
    /// Institution-reported total value (`quantity * institution_price`).
    pub institution_value: Decimal,
    /// ISO-4217 currency code.
    #[serde(default)]
    pub iso_currency_code: Option<String>,
}

/// Security reference metadata returned by `/investments/holdings/get`.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaidWireSecurity {
    /// Plaid `security_id`.
    pub security_id: String,
    /// Ticker symbol (e.g. `"AAPL"`, `"VOO"`), `None` for some workplace CITs/funds.
    #[serde(default)]
    pub ticker_symbol: Option<String>,
    /// Human security name.
    #[serde(default)]
    pub name: Option<String>,
    /// Security type (`"equity"`, `"etf"`, `"mutual fund"`, `"cash"`, etc.).
    #[serde(rename = "type", default)]
    pub security_type: Option<String>,
    /// `true` for brokerage sweep cash / money-market cash equivalents.
    #[serde(default)]
    pub is_cash_equivalent: Option<bool>,
    /// Previous close price, if available.
    #[serde(default)]
    pub close_price: Option<Decimal>,
}

/// Response envelope from Plaid `/investments/holdings/get`.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaidInvestmentsHoldingsResponse {
    /// Investment accounts belonging to this Item.
    #[serde(default)]
    pub accounts: Vec<PlaidHoldingAccount>,
    /// All holdings across those accounts.
    #[serde(default)]
    pub holdings: Vec<PlaidWireHolding>,
    /// Deduplicated security metadata referenced by `holdings`.
    #[serde(default)]
    pub securities: Vec<PlaidWireSecurity>,
}

/// The part of Plaid's `/item/get` response the pre-sync refresh reads:
/// `status.{transactions,investments}.last_successful_update`, when Plaid last
/// fetched that product's data from the institution.
#[derive(Debug, Clone, Deserialize)]
struct ItemGetResponse {
    #[serde(default)]
    status: Option<ItemGetStatus>,
}

#[derive(Debug, Clone, Deserialize)]
struct ItemGetStatus {
    #[serde(default)]
    transactions: Option<ItemProductStatus>,
    #[serde(default)]
    investments: Option<ItemProductStatus>,
}

#[derive(Debug, Clone, Deserialize)]
struct ItemProductStatus {
    #[serde(default)]
    last_successful_update: Option<chrono::DateTime<chrono::Utc>>,
}

/// `/transactions/refresh` and `/investments/refresh` answer with only a
/// `request_id`.
#[derive(Debug, Clone, Deserialize)]
struct RefreshResponse {}

/// Response envelope from Plaid `/accounts/balance/get`.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaidAccountsBalanceResponse {
    /// Accounts and their current/available balances.
    #[serde(default)]
    pub accounts: Vec<PlaidHoldingAccount>,
}

/// Strip any chance of a secret leaking via a reqwest error's URL/body echo.
/// reqwest errors can include the request URL; tokens live in the body, never the
/// URL, but we defensively keep the description to the error kind only.
fn redact(e: &reqwest::Error) -> String {
    // Describe the failure category without echoing any request body.
    if e.is_timeout() {
        "timeout".to_owned()
    } else if e.is_connect() {
        "connect".to_owned()
    } else if e.is_decode() {
        "decode".to_owned()
    } else {
        "request".to_owned()
    }
}

// ---------------------------------------------------------------------------
// Wire envelopes (request)
// ---------------------------------------------------------------------------

/// Every Plaid request carries `client_id` + `secret` alongside the call body.
#[derive(Serialize)]
struct PlaidAuthEnvelope<'a, B: Serialize> {
    client_id: &'a str,
    secret: &'a str,
    #[serde(flatten)]
    body: B,
}

#[derive(Serialize)]
struct LinkTokenCreateBody<'a> {
    user: LinkUser<'a>,
    client_name: &'a str,
    products: Vec<&'a str>,
    country_codes: Vec<&'a str>,
    language: &'a str,
}

#[derive(Serialize)]
struct LinkUser<'a> {
    client_user_id: &'a str,
}

#[derive(Serialize)]
struct PublicTokenExchangeBody<'a> {
    public_token: &'a str,
}

#[derive(Serialize)]
struct TransactionsSyncBody<'a> {
    access_token: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<&'a str>,
}

#[derive(Serialize)]
struct AccessTokenOnlyBody<'a> {
    access_token: &'a str,
}

#[derive(Serialize)]
struct SandboxPublicTokenBody<'a> {
    institution_id: &'a str,
    initial_products: &'a [&'a str],
}

#[derive(Deserialize)]
struct SandboxPublicTokenResponse {
    public_token: String,
}

// ---------------------------------------------------------------------------
// Wire envelopes (response)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct LinkTokenCreateResponse {
    link_token: String,
}

#[derive(Deserialize)]
struct PublicTokenExchangeResponse {
    access_token: String,
    item_id: String,
}

// The `/transactions/sync` response DTOs (`TransactionsSyncResponse` +
// `WireTransaction` / `WireRemoved` / `WireAccount`) live in `super::wire` so the
// local-dev `MockPlaidApi` deserializes its fixtures through the SAME serde path
// the live client uses (`STAGE-1` fidelity requirement).

#[derive(Deserialize)]
struct PlaidApiError {
    #[serde(default)]
    error_type: String,
    #[serde(default)]
    error_code: String,
}

// ---------------------------------------------------------------------------
// Port impl
// ---------------------------------------------------------------------------

#[async_trait]
impl super::refresh::BankRefresh for HttpPlaidApi {
    async fn last_bank_fetch(
        &self,
        access_token: &str,
        product: super::refresh::RefreshProduct,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>, PlaidError> {
        use super::refresh::RefreshProduct;
        let resp: ItemGetResponse = self
            .post("/item/get", AccessTokenOnlyBody { access_token })
            .await?;
        Ok(resp
            .status
            .and_then(|s| match product {
                RefreshProduct::Transactions => s.transactions,
                RefreshProduct::Investments => s.investments,
            })
            .and_then(|t| t.last_successful_update))
    }

    async fn request_refresh(
        &self,
        access_token: &str,
        product: super::refresh::RefreshProduct,
    ) -> Result<(), PlaidError> {
        use super::refresh::RefreshProduct;
        let path = match product {
            RefreshProduct::Transactions => "/transactions/refresh",
            RefreshProduct::Investments => "/investments/refresh",
        };
        let _: RefreshResponse = self
            .post(path, AccessTokenOnlyBody { access_token })
            .await?;
        Ok(())
    }
}

#[async_trait]
impl PlaidApi for HttpPlaidApi {
    async fn create_link_token(&self, request: &LinkTokenRequest) -> Result<LinkToken, PlaidError> {
        // Refuse any money-movement product BEFORE we ever call Plaid (SPEC §6).
        request.assert_no_money_movement()?;

        let products: Vec<&str> = request.products.iter().map(|p| p.as_plaid_str()).collect();
        let body = LinkTokenCreateBody {
            user: LinkUser {
                client_user_id: &request.user_id.value().to_string(),
            },
            client_name: "Budget Tracker",
            products,
            country_codes: vec!["US"],
            language: "en",
        };
        let resp: LinkTokenCreateResponse = self.post("/link/token/create", body).await?;
        Ok(LinkToken(resp.link_token))
    }

    async fn exchange_public_token(
        &self,
        public_token: &str,
    ) -> Result<AccessTokenExchange, PlaidError> {
        let body = PublicTokenExchangeBody { public_token };
        let resp: PublicTokenExchangeResponse =
            self.post("/item/public_token/exchange", body).await?;
        // The access_token is secret: returned to the caller to write to the vault,
        // never logged here (BUDGET-PLAID-TOKEN-VAULT-1).
        Ok(AccessTokenExchange {
            access_token: resp.access_token,
            plaid_item_id: resp.item_id,
        })
    }

    async fn transactions_sync(
        &self,
        access_token: &str,
        cursor: Option<&str>,
    ) -> Result<PlaidSyncPage, PlaidError> {
        let body = TransactionsSyncBody {
            access_token,
            cursor,
        };
        let resp: TransactionsSyncResponse = self.post("/transactions/sync", body).await?;
        Ok(resp.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use budget_domain::ids::UserId;
    use budget_domain::plaid_api::PlaidProduct;
    use uuid::Uuid;

    fn client() -> HttpPlaidApi {
        HttpPlaidApi::new(
            Client::new(),
            PlaidCredentials {
                client_id: "test-client".to_owned(),
                secret: "test-secret".to_owned(),
            },
            PlaidEnvironment::Sandbox,
        )
    }

    #[test]
    fn base_url_per_environment() {
        assert_eq!(
            PlaidEnvironment::Sandbox.base_url(),
            "https://sandbox.plaid.com"
        );
        assert_eq!(
            PlaidEnvironment::Production.base_url(),
            "https://production.plaid.com"
        );
    }

    #[tokio::test]
    async fn create_link_token_refuses_money_movement_before_calling_plaid() {
        // A Transfer product must be refused locally — no network call (SPEC §6).
        let api = client();
        let request = LinkTokenRequest {
            user_id: UserId::new(Uuid::new_v4()),
            products: vec![PlaidProduct::Transactions, PlaidProduct::Transfer],
        };
        let result = api.create_link_token(&request).await;
        assert!(
            matches!(result, Err(PlaidError::MoneyMovementProductRequested(_))),
            "Transfer must be refused before any Plaid call"
        );
    }

    #[test]
    fn transactions_only_request_passes_the_guard() {
        let request = LinkTokenRequest::transactions_only(UserId::new(Uuid::new_v4()));
        assert!(request.assert_no_money_movement().is_ok());
        // And it requests exactly Transactions + Accounts, nothing that moves money.
        assert!(request.products.iter().all(|p| !p.moves_money()));
        assert!(request.products.contains(&PlaidProduct::Transactions));
        assert!(request.products.contains(&PlaidProduct::Accounts));
    }

    #[tokio::test]
    async fn sandbox_public_token_refuses_production_environment() {
        let prod = HttpPlaidApi::new(
            Client::new(),
            PlaidCredentials {
                client_id: "test-client".to_owned(),
                secret: "test-secret".to_owned(),
            },
            PlaidEnvironment::Production,
        );
        let res = prod
            .sandbox_create_public_token("ins_109508", &["transactions"])
            .await;
        assert!(res.is_err());
    }

    #[test]
    fn detects_item_login_required_error() {
        let login_err = PlaidError::Api(
            "/investments/holdings/get: 400 Bad Request: ITEM_ERROR/ITEM_LOGIN_REQUIRED".to_owned(),
        );
        assert!(HttpPlaidApi::is_item_login_required(&login_err));
        let other = PlaidError::Api("/investments/holdings/get: 500".to_owned());
        assert!(!HttpPlaidApi::is_item_login_required(&other));
    }
}
