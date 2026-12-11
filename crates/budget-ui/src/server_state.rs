//! Server-side application state for the Dioxus server functions
//! (`BUDGET-AUTH-GATE-1`, `SPEC §9.1`, `D1`).
//!
//! This module is **server-only** (`#[cfg(feature = "server")]`): it pulls the
//! `budget-app-services` use-case layer and the `budget-infrastructure` repos +
//! auth adapters, none of which may enter the wasm32 client graph. It is the one
//! place the concrete persistence + auth collaborators are wired together for the
//! server-function entry layer.
//!
//! ## What it holds
//!
//! - [`AppState::users`] — the [`UserRepository`] the [`AuthedUser`] gate
//!   (`services::gate`) loads the authenticated user through.
//! - [`AppState::auth`] — the [`AuthService`] the login server function calls to
//!   verify password + mandatory TOTP (`SPEC §9.1`).
//! - [`MonthViewState`] — the repos + lifecycle service the B4 month-view server
//!   functions use (`get_month_view`, `ensure_month`). Extracted from the Axum
//!   extension inside each server function via [`MonthViewState::extract`].
//!
//! ## How a server function reaches it
//!
//! The state is mounted on the Axum router as an [`axum::Extension`] layer in
//! `budget-server`'s `main` (so it applies to the server-function routes too).
//! Inside a server function it is pulled back out via
//! [`FullstackContext::extract`] of `Extension<AppState>` — see
//! [`crate::services::gate`], which centralizes that extraction so no server
//! function reaches for the state directly. The state is cheaply cloneable
//! (`Arc` handles), as Axum's `Extension` requires.

pub mod retirement;
pub mod signin;

use std::sync::Arc;

use budget_app_services::AuthService;
use budget_domain::repositories::UserRepository;
use budget_domain::repositories::{BudgetRepository, MonthRepository, TransactionRepository};
use budget_infrastructure::auth::{Argon2idHasher, BypassTotpService, Rfc6238TotpService};
use budget_infrastructure::{
    PostgresBudgetRepository, PostgresMonthRepository, PostgresTransactionRepository,
    PostgresUserRepository, PostgresWebauthnCredentialRepository, WebauthnService,
};
use sea_orm::DatabaseConnection;

/// The default relying-party id when `WEBAUTHN_RP_ID` is unset (local dev).
const DEFAULT_RP_ID: &str = "localhost";
/// The default relying-party origin when `WEBAUTHN_RP_ORIGIN` is unset (local
/// dev over the `dx serve` default port).
const DEFAULT_RP_ORIGIN: &str = "http://localhost:8080";
/// The human-readable relying-party name shown by the OS passkey prompt.
const RP_NAME: &str = "Budget Tracker";

/// The server-side state shared with every server function.
///
/// Cloning is cheap: every field is an `Arc` (or `Arc`-backed service), so the
/// state can be stored in an Axum [`Extension`](axum::Extension) layer and pulled
/// into each server-function invocation without deep copies.
#[derive(Clone)]
pub struct AppState {
    /// Loads the authenticated user for the [`AuthedUser`](crate::services::gate)
    /// gate, and scopes data queries to `user_id` (`SPEC §9.1`).
    pub users: Arc<dyn UserRepository>,
    /// Authentication use cases: password (Argon2) + mandatory TOTP verification
    /// establishing a session, TOTP enrollment, passkey persistence
    /// (`BUDGET-AUTH-GATE-1`).
    pub auth: Arc<AuthService>,
    /// The `webauthn-rs` passkey ceremony engine (`SPEC §9.1`: biometric login).
    /// Built once per process from the relying-party config; the passkey
    /// register/authenticate server functions drive the start/finish ceremonies
    /// through it.
    pub webauthn: Arc<WebauthnService>,
}

impl AppState {
    /// Assemble the server state from collaborators.
    ///
    /// Used directly by tests that inject fakes; production code uses
    /// [`AppState::from_connections`].
    #[must_use]
    pub fn new(
        users: Arc<dyn UserRepository>,
        auth: Arc<AuthService>,
        webauthn: Arc<WebauthnService>,
    ) -> Self {
        Self {
            users,
            auth,
            webauthn,
        }
    }

    /// Wire the production state from two live `SeaORM` connections — one for the
    /// user repository, one for the webauthn-credential repository.
    ///
    /// Two connections (rather than one cloned) are taken deliberately: under the
    /// `mock` dev-feature `SeaORM`'s [`DatabaseConnection`] drops `Clone` (the same
    /// caveat the live integration tests handle with a fresh connection), so the
    /// state assembles from independent connections instead of cloning one. The
    /// shared `users` handle is reused for the [`AuthedUser`](crate::services::gate)
    /// gate's lookup (`SPEC §9`: single user, no multi-user code).
    ///
    /// The `webauthn-rs` engine's relying-party id + origin come from the
    /// `WEBAUTHN_RP_ID` / `WEBAUTHN_RP_ORIGIN` environment variables (defaulting to
    /// `localhost` / `http://localhost:8080` for a local `dx serve` run). In
    /// production these MUST be set to the deployed HTTPS origin (`SPEC §9.1`:
    /// passkeys are phishing-resistant precisely because the browser binds the
    /// assertion to this exact origin).
    ///
    /// # Errors
    /// Returns the `webauthn-rs` builder error string if `WEBAUTHN_RP_ORIGIN` is
    /// not a valid URL or the relying-party parameters are rejected.
    pub fn from_connections(
        users_db: DatabaseConnection,
        credentials_db: DatabaseConnection,
    ) -> Result<Self, String> {
        let users: Arc<dyn UserRepository> = Arc::new(PostgresUserRepository::new(users_db));
        let credentials = Arc::new(PostgresWebauthnCredentialRepository::new(credentials_db));
        let passwords = Arc::new(Argon2idHasher::new());

        let totp = totp_from_env();

        let auth = Arc::new(AuthService::new(
            users.clone(),
            credentials,
            passwords,
            totp,
        ));

        let rp_id = std::env::var("WEBAUTHN_RP_ID").unwrap_or_else(|_| DEFAULT_RP_ID.to_owned());
        let rp_origin =
            std::env::var("WEBAUTHN_RP_ORIGIN").unwrap_or_else(|_| DEFAULT_RP_ORIGIN.to_owned());
        let webauthn =
            Arc::new(WebauthnService::new(&rp_id, &rp_origin, RP_NAME).map_err(|e| e.to_string())?);

        Ok(Self {
            users,
            auth,
            webauthn,
        })
    }
}

/// The TOTP engine: the real RFC-6238 engine by default; the dev bypass ONLY on
/// the exact `TOTP_BYPASS=dev` opt-in (mirroring `AI_MODE=mock` /
/// `PLAID_MODE=mock`). The bypass accepts any code so a developer can sign in
/// locally without an enrolled authenticator; it must NEVER be set in
/// production, where it would render the second factor inert.
pub(crate) fn totp_from_env() -> Arc<dyn budget_domain::auth::TotpService> {
    if std::env::var("TOTP_BYPASS").as_deref() == Ok("dev") {
        tracing::warn!(
            "TOTP_BYPASS=dev — TOTP verification is DISABLED (every code is \
             accepted). This is a LOCAL-TESTING path; it must NEVER be set in \
             production (SPEC §9.1: the second factor is mandatory)."
        );
        Arc::new(BypassTotpService::new())
    } else {
        Arc::new(Rfc6238TotpService::new())
    }
}

// ---------------------------------------------------------------------------
// MonthViewState — the additional server state for B4 month-view server fns
// ---------------------------------------------------------------------------

/// Server state used by the B4 month-view server functions (`get_month_view`,
/// `ensure_month`).
///
/// Holds the concrete repos and the lifecycle service the month-view read path
/// needs. Mounted as an Axum `Extension` layer alongside [`AppState`] in
/// `budget-server`'s `main`. Extracted inside each server function by
/// [`MonthViewState::extract`].
///
/// `Arc`-backed throughout so cloning is cheap per Axum's `Extension` contract.
#[derive(Clone)]
pub struct MonthViewState {
    /// Month repository — look up a specific `(year, month)`.
    pub months: Arc<dyn MonthRepository>,
    /// Budget repository — list the categories for a budget version.
    pub budgets: Arc<dyn BudgetRepository>,
    /// Transaction repository — `category_spent_for_month` single-query aggregation.
    pub transactions: Arc<dyn TransactionRepository>,
    /// Fund repository — `list_buffer_financed_transaction_ids` (`SPEC §4.9` D7):
    /// the full-price tracking rows the ledger day-totals must exclude so they match
    /// the month-close net (`BUDGET-NO-DOUBLE-CHARGE-1`).
    pub funds: Arc<dyn budget_domain::repositories::FundRepository>,
    /// Month lifecycle — `ensure_current_month` (lazy-init, idempotent).
    pub lifecycle: Arc<budget_app_services::MonthLifecycleService>,
}

impl MonthViewState {
    /// Assemble from independent live `SeaORM` connections.
    ///
    /// Each component gets its own `DatabaseConnection` handle: under the `SeaORM`
    /// `mock` dev-feature `DatabaseConnection` drops `Clone`, so the pattern from
    /// `AppState::from_connections` carries over. The `UoW` provider takes a
    /// dedicated connection (required to open write transactions for
    /// `ensure_current_month`).
    ///
    /// Build `MonthViewState` from already-assembled domain ports.
    ///
    /// At startup `server.rs` resolves the single user's `paycheck_config` via
    /// [`resolve_income_expectation`] into a real
    /// [`ConfigDrivenIncomeExpectation`](budget_app_services::ConfigDrivenIncomeExpectation)
    /// (`DRIFT_REPORT` MUST-FIX #1), falling back to
    /// [`UnwiredIncomeStub`](budget_app_services::UnwiredIncomeStub) only when
    /// no user or `paycheck_config` exists yet (so any unexpected budgeted-income
    /// rollover fails loud rather than silently inflating).
    pub fn new(
        months: Arc<dyn MonthRepository>,
        budgets: Arc<dyn BudgetRepository>,
        transactions: Arc<dyn TransactionRepository>,
        funds: Arc<dyn budget_domain::repositories::FundRepository>,
        lifecycle: Arc<budget_app_services::MonthLifecycleService>,
    ) -> Self {
        Self {
            months,
            budgets,
            transactions,
            funds,
            lifecycle,
        }
    }

    /// Wire from five independent `DatabaseConnection` handles with the
    /// fail-loud [`UnwiredIncomeStub`].
    ///
    /// Prefer [`Self::from_connections_with_income`] whenever a real
    /// [`ConfigDrivenIncomeExpectation`](budget_app_services::ConfigDrivenIncomeExpectation)
    /// can be loaded at startup.
    #[must_use]
    pub fn from_connections(
        months_db: DatabaseConnection,
        budgets_db: DatabaseConnection,
        transactions_db: DatabaseConnection,
        funds_db: DatabaseConnection,
        uow_db: DatabaseConnection,
    ) -> Self {
        use budget_app_services::{IncomeExpectation, UnwiredIncomeStub};

        let income: Arc<dyn IncomeExpectation> = Arc::new(UnwiredIncomeStub::new());
        Self::from_connections_with_income(
            months_db,
            budgets_db,
            transactions_db,
            funds_db,
            uow_db,
            income,
        )
    }

    /// Wire from five independent `DatabaseConnection` handles plus an explicit
    /// [`IncomeExpectation`](budget_app_services::IncomeExpectation) (typically
    /// [`ConfigDrivenIncomeExpectation`](budget_app_services::ConfigDrivenIncomeExpectation)
    /// loaded from `paycheck_config`, resolving `DRIFT_REPORT` MUST-FIX #1).
    #[must_use]
    pub fn from_connections_with_income(
        months_db: DatabaseConnection,
        budgets_db: DatabaseConnection,
        transactions_db: DatabaseConnection,
        funds_db: DatabaseConnection,
        uow_db: DatabaseConnection,
        income: Arc<dyn budget_app_services::IncomeExpectation>,
    ) -> Self {
        use budget_app_services::MonthLifecycleService;
        use budget_domain::repositories::FundRepository;
        use budget_domain::uow::UowProvider;
        use budget_infrastructure::{PostgresFundRepository, SeaOrmUowProvider};

        let months: Arc<dyn MonthRepository> = Arc::new(PostgresMonthRepository::new(months_db));
        let budgets: Arc<dyn BudgetRepository> =
            Arc::new(PostgresBudgetRepository::new(budgets_db));
        let transactions: Arc<dyn TransactionRepository> =
            Arc::new(PostgresTransactionRepository::new(transactions_db));
        let funds: Arc<dyn FundRepository> = Arc::new(PostgresFundRepository::new(funds_db));

        let uow: Arc<dyn UowProvider> = Arc::new(SeaOrmUowProvider::new(uow_db));

        let lifecycle = Arc::new(MonthLifecycleService::new(
            months.clone(),
            budgets.clone(),
            transactions.clone(),
            funds.clone(),
            uow,
            income,
        ));

        Self {
            months,
            budgets,
            transactions,
            funds,
            lifecycle,
        }
    }

    /// Extract the `MonthViewState` from the current server-function request.
    ///
    /// # Errors
    ///
    /// Returns a `500` error if the extension is absent (wiring fault in `main.rs`).
    pub async fn extract() -> Result<Self, dioxus::prelude::ServerFnError> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        let Extension(state) = FullstackContext::extract::<Extension<Self>, _>()
            .await
            .map_err(|_| dioxus::prelude::ServerFnError::ServerError {
                message: "month-view state unavailable (wiring fault)".to_owned(),
                code: 500,
                details: None,
            })?;
        Ok(state)
    }
}

// ---------------------------------------------------------------------------
// TriageState — the server state for the BACKEND-3 Pull / Pending / triage fns
// ---------------------------------------------------------------------------

/// Server state for the Pull -> Pending -> triage server functions
/// (`SPEC §7`, BACKEND-3): the manual Plaid pull, the triage inbox read, and the
/// atomic triage write.
///
/// Holds the [`PlaidSyncService`] (the manual Pull, `SPEC §6`) and the
/// [`TriageService`] (the inbox + atomic triage, `SPEC §7`). The
/// [`PlaidSyncService`] is OPTIONAL: it requires the Plaid credentials + Key Vault
/// URL, which are absent in a local dev run without bank linking. When `None`, the
/// Pull server function returns a clear `503` (the inbox + triage still work over
/// whatever rows already exist). `Arc`-backed so cloning into the Axum `Extension`
/// is cheap.
#[derive(Clone)]
pub struct TriageState {
    /// The triage use case: the inbox read + the atomic triage write (`SPEC §7`).
    pub triage: Arc<budget_app_services::TriageService>,
    /// The Plaid sync use case driving the manual Pull (`SPEC §6`). `None` when
    /// Plaid is not configured (no credentials / vault) — the Pull fn then 503s.
    pub plaid: Option<Arc<budget_app_services::PlaidSyncService>>,
    /// Account repository for resolving & auto-creating bank/last-4 accounts
    /// during CSV uploads and triage display (`m0012`).
    pub accounts: Option<Arc<dyn budget_domain::repositories::PlaidItemRepository>>,
}

impl TriageState {
    /// Assemble from collaborators (used directly by tests injecting fakes).
    #[must_use]
    pub fn new(
        triage: Arc<budget_app_services::TriageService>,
        plaid: Option<Arc<budget_app_services::PlaidSyncService>>,
    ) -> Self {
        Self {
            triage,
            plaid,
            accounts: None,
        }
    }

    /// Attach a [`PlaidItemRepository`] for bank/last-4 account linking.
    #[must_use]
    pub fn with_accounts(
        mut self,
        accounts: Arc<dyn budget_domain::repositories::PlaidItemRepository>,
    ) -> Self {
        self.accounts = Some(accounts);
        self
    }

    /// Wire the production state from independent live `SeaORM` connections.
    ///
    /// The triage service is always wired. The Plaid sync service is wired only when
    /// the Plaid credentials (`PLAID_CLIENT_ID` / `PLAID_SECRET`) AND the Key Vault
    /// URL (`KEY_VAULT_URL`) are present in the environment; otherwise it is `None`
    /// and the Pull server function returns `503` (bank linking is a deploy-time
    /// concern, `SPEC §6`/`§12`). Each component takes its own connection (the
    /// `SeaORM` `mock`-feature `Clone` caveat, as elsewhere in this module).
    ///
    /// # Errors
    /// Returns the Key Vault construction error string if `KEY_VAULT_URL` is set but
    /// invalid.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub fn from_connections(
        transactions_db: DatabaseConnection,
        funds_db: DatabaseConnection,
        fund_budgets_db: DatabaseConnection,
        carryover_months_db: DatabaseConnection,
        fund_uow_db: DatabaseConnection,
        triage_uow_db: DatabaseConnection,
        plaid_items_db: DatabaseConnection,
        plaid_months_db: DatabaseConnection,
        plaid_users_db: DatabaseConnection,
        plaid_txns_db: DatabaseConnection,
        plaid_engine_uow_db: DatabaseConnection,
        plaid_sync_uow_db: DatabaseConnection,
    ) -> Result<Self, String> {
        use budget_app_services::{CarryoverService, FundService, TriageService};
        use budget_domain::repositories::{
            BudgetRepository, FundRepository, MonthRepository, TransactionRepository,
        };
        use budget_domain::uow::UowProvider;
        use budget_infrastructure::{
            PostgresBudgetRepository, PostgresFundRepository, PostgresMonthRepository,
            PostgresTransactionRepository, SeaOrmUowProvider,
        };

        // FundService (the money-math home the triage treatments reuse).
        let fund_txns: Arc<dyn TransactionRepository> =
            Arc::new(PostgresTransactionRepository::new(transactions_db));
        let funds: Arc<dyn FundRepository> = Arc::new(PostgresFundRepository::new(funds_db));
        let fund_budgets: Arc<dyn BudgetRepository> =
            Arc::new(PostgresBudgetRepository::new(fund_budgets_db));
        let fund_uow: Arc<dyn UowProvider> = Arc::new(SeaOrmUowProvider::new(fund_uow_db));
        let fund_service = Arc::new(FundService::new(
            Arc::clone(&funds),
            Arc::clone(&fund_txns),
            Arc::clone(&fund_budgets),
            fund_uow,
        ));
        // Carryover corrections for triage that touches an already-rolled month.
        let carryover_months: Arc<dyn MonthRepository> =
            Arc::new(PostgresMonthRepository::new(carryover_months_db));
        let carryover = Arc::new(CarryoverService::new(
            carryover_months,
            Arc::clone(&fund_txns),
            fund_budgets,
        ));

        // The triage service's own transaction repo + unit of work (its atomic
        // category/comment + treatment write).
        let triage_txns: Arc<dyn TransactionRepository> =
            Arc::new(PostgresTransactionRepository::new(plaid_txns_db));
        let triage_uow: Arc<dyn UowProvider> = Arc::new(SeaOrmUowProvider::new(triage_uow_db));
        // The Plaid sync engine reaches the same corrections through the domain
        // port (`ARCH-STRICT-LAYERING-1`, docs/PLAID_SYNC_DESIGN.md §2.4).
        let carryover_corrector: Arc<dyn budget_domain::carryover::CarryoverCorrector> =
            Arc::clone(&carryover) as Arc<dyn budget_domain::carryover::CarryoverCorrector>;
        let triage = Arc::new(TriageService::new(
            Arc::clone(&triage_txns),
            Arc::clone(&fund_service),
            triage_uow,
            carryover,
        ));

        // Plaid is wired only when configured.
        let plaid = Self::wire_plaid(
            plaid_items_db,
            plaid_months_db,
            plaid_users_db,
            plaid_engine_uow_db,
            plaid_sync_uow_db,
            triage_txns,
            carryover_corrector,
        )?;

        Ok(Self::new(triage, plaid))
    }

    /// Wire the [`PlaidSyncService`], selecting the Plaid client + secret vault
    /// by an explicit opt-in (`STAGE-1` local testing):
    ///
    /// - **`PLAID_MODE=mock`** (explicit opt-in): wire the in-process
    ///   [`MockPlaidApi`] + [`InMemorySecretVault`] so the whole Pull -> Pending
    ///   -> triage path runs LOCALLY with fake bank data and NO real Plaid / Neon
    ///   / Azure. A clear `WARN` is logged at startup. Requires NO Plaid
    ///   credentials or Key Vault URL.
    /// - **anything else / unset** (the default/production path, unchanged): wire
    ///   the real [`HttpPlaidApi`] + [`AzureKeyVault`] iff the credentials
    ///   (`PLAID_CLIENT_ID` / `PLAID_SECRET`) AND the Key Vault URL
    ///   (`KEY_VAULT_URL`) are present; otherwise `Ok(None)` and the Pull server
    ///   function returns `503` (bank linking is a deploy-time concern).
    ///
    /// CRITICAL SAFETY (`STAGE-1`): the mock is OFF by default. Only the exact
    /// string `PLAID_MODE=mock` selects it; a misconfigured prod (the var unset,
    /// or any other value) keeps the real client + real Key Vault. The mock can
    /// never be reached silently.
    fn wire_plaid(
        plaid_items_db: DatabaseConnection,
        plaid_months_db: DatabaseConnection,
        plaid_users_db: DatabaseConnection,
        plaid_engine_uow_db: DatabaseConnection,
        plaid_sync_uow_db: DatabaseConnection,
        plaid_txns: Arc<dyn budget_domain::repositories::TransactionRepository>,
        carryover: Arc<dyn budget_domain::carryover::CarryoverCorrector>,
    ) -> Result<Option<Arc<budget_app_services::PlaidSyncService>>, String> {
        use budget_app_services::PlaidSyncService;
        use budget_domain::auth::SecretVault;
        use budget_domain::plaid_api::{PlaidApi, PlaidSyncEngine};
        use budget_domain::repositories::{MonthRepository, PlaidItemRepository, UserRepository};
        use budget_domain::uow::UowProvider;
        use budget_infrastructure::{
            AzureKeyVault, HttpPlaidApi, InMemorySecretVault, MockPlaidApi, PlaidCredentials,
            PlaidEnvironment, PostgresMonthRepository, PostgresPlaidItemRepository,
            PostgresUserRepository, SeaOrmPlaidSyncEngine, SeaOrmUowProvider,
        };

        // Select the Plaid client + secret vault. The mock is reached ONLY by the
        // exact `PLAID_MODE=mock` opt-in; every other case (incl. unset) takes the
        // real, unchanged production path.
        let mock_mode = std::env::var("PLAID_MODE").as_deref() == Ok("mock");
        let (plaid_api, vault): (Arc<dyn PlaidApi>, Arc<dyn SecretVault>) = if mock_mode {
            // One clear, loud line so an operator can never mistake a mock run for
            // a real one. No secret material (there is none) reaches the log.
            tracing::warn!(
                "PLAID_MODE=mock — using the LOCAL MockPlaidApi + in-memory secret store \
                 (fake bank data; NO real Plaid / Key Vault). This is a local-testing path; \
                 it must NEVER be set in production."
            );
            (
                Arc::new(MockPlaidApi::new()),
                Arc::new(InMemorySecretVault::new()),
            )
        } else {
            let non_empty = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
            let (Some(client_id), Some(secret)) =
                (non_empty("PLAID_CLIENT_ID"), non_empty("PLAID_SECRET"))
            else {
                // Not configured: Sync Plaid will 503. The inbox + triage still
                // operate over existing rows.
                return Ok(None);
            };

            let is_production = std::env::var("PLAID_ENV").as_deref() == Ok("production");
            let environment = if is_production {
                PlaidEnvironment::Production
            } else {
                PlaidEnvironment::Sandbox
            };
            let api: Arc<dyn PlaidApi> = Arc::new(HttpPlaidApi::with_default_client(
                PlaidCredentials { client_id, secret },
                environment,
            ));
            // The same vault choice as the Sync Plaid server fn
            // (`docs/PLAID_TOKEN_RUNBOOK.md`): Azure Key Vault when configured;
            // otherwise, outside production only, tokens from local env vars.
            // Production without a Key Vault stays unwired
            // (`BUDGET-PLAID-TOKEN-VAULT-1`).
            let vault: Arc<dyn SecretVault> = match non_empty("KEY_VAULT_URL") {
                Some(vault_url) => {
                    Arc::new(AzureKeyVault::new(&vault_url).map_err(|e| e.to_string())?)
                }
                None if !is_production => {
                    Arc::new(budget_infrastructure::auth::EnvSecretVault::from_env())
                }
                None => return Ok(None),
            };
            (api, vault)
        };

        // The repositories + unit-of-work wiring is identical for both paths: only
        // the Plaid client + secret vault differ above.
        let plaid_items: Arc<dyn PlaidItemRepository> =
            Arc::new(PostgresPlaidItemRepository::new(plaid_items_db));
        let plaid_months: Arc<dyn MonthRepository> =
            Arc::new(PostgresMonthRepository::new(plaid_months_db));
        let plaid_users: Arc<dyn UserRepository> =
            Arc::new(PostgresUserRepository::new(plaid_users_db));
        let engine_uow: Arc<dyn UowProvider> =
            Arc::new(SeaOrmUowProvider::new(plaid_engine_uow_db));
        let sync_uow: Arc<dyn UowProvider> = Arc::new(SeaOrmUowProvider::new(plaid_sync_uow_db));

        let engine: Arc<dyn PlaidSyncEngine> = Arc::new(SeaOrmPlaidSyncEngine::new(
            Arc::clone(&plaid_api),
            plaid_txns,
            Arc::clone(&plaid_months),
            Arc::clone(&plaid_items),
            engine_uow,
            carryover,
        ));

        Ok(Some(Arc::new(PlaidSyncService::new(
            plaid_api,
            engine,
            vault,
            plaid_items,
            plaid_users,
            sync_uow,
        ))))
    }

    /// Extract the `TriageState` from the current server-function request.
    ///
    /// # Errors
    ///
    /// Returns a `500` error if the extension is absent (wiring fault in `main.rs`).
    pub async fn extract() -> Result<Self, dioxus::prelude::ServerFnError> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        let Extension(state) = FullstackContext::extract::<Extension<Self>, _>()
            .await
            .map_err(|_| dioxus::prelude::ServerFnError::ServerError {
                message: "triage state unavailable (wiring fault)".to_owned(),
                code: 500,
                details: None,
            })?;
        Ok(state)
    }
}

// ---------------------------------------------------------------------------
// PortfolioState — server state for the AI Portfolio Insights server functions
// ---------------------------------------------------------------------------

/// How [`PortfolioState`] builds an [`InvestmentAdvisor`] for a review run
/// (`docs/AI_FEATURE_DESIGN.md §Phase 6`, Zach's locked decision #4).
///
/// Selected ONCE at wiring time by the `AI_MODE` env var, mirroring
/// `PLAID_MODE`:
/// - **`AI_MODE=mock`** → [`PortfolioAdvisorMode::Mock`]: the fixture-driven
///   `MockInvestmentAdvisor` (zero network). The chosen `model_id` is still
///   validated against the allow-list, but the mock ignores it.
/// - **anything else / unset** → [`PortfolioAdvisorMode::Real`]: a real
///   [`GeminiAdvisor`] built PER REQUEST with the validated `model_id` (locked
///   decision #1), reading its API key from the vault. A misconfigured prod can
///   NEVER silently reach the mock.
#[derive(Clone)]
pub enum PortfolioAdvisorMode {
    /// Mock advisor (`AI_MODE=mock`): zero network, fixture-driven.
    Mock,
    /// Real Gemini advisor: a `GeminiAdvisor` is built per request with the
    /// chosen model id, reading its API key from this vault.
    Real {
        /// The secret vault the per-request `GeminiAdvisor` reads its API key from
        /// (`BUDGET-PLAID-TOKEN-VAULT-1`).
        vault: Arc<dyn budget_domain::auth::SecretVault>,
    },
}

/// Server state for the AI Portfolio Insights server functions
/// (`docs/AI_FEATURE_DESIGN.md §Phase 2`/`§Phase 6`).
///
/// Holds the manual position/cash-balance persistence adapters the positions UI
/// reads/writes through, the market-data provider, the review-run audit
/// repository + unit of work, and the advisor selection mode. The review use-case
/// is built PER REQUEST (`build_review_service`) because the chosen model id is a
/// per-request input (locked decision #1) and a `GeminiAdvisor` is constructed for
/// that exact model.
///
/// `Arc`-backed so cloning into the Axum `Extension` is cheap.
#[derive(Clone)]
pub struct PortfolioState {
    /// The manual positions read/write adapter (`PositionRepository`, also the
    /// review use-case's `PositionSource` via trait upcast).
    pub position_source: Arc<dyn budget_domain::repositories::PositionRepository>,
    /// The manual cash-balances read/write adapter (`CashBalanceRepository`, also
    /// the review use-case's `CashBalanceSource`), bound to the single app user.
    pub balance_source: Arc<dyn budget_domain::repositories::CashBalanceRepository>,
    /// The market-data provider for per-ticker quote resolution. The Phase-6
    /// fallback chain (Finnhub → Stooq → manual → None) on the real path; the
    /// `MockMarketDataProvider` under `AI_MODE=mock`.
    pub market: Arc<dyn budget_domain::portfolio::MarketDataProvider>,
    /// The append-only review-run audit repository (`§Phase 5` persist step).
    pub review_runs: Arc<dyn budget_domain::repositories::ReviewRunRepository>,
    /// The unit-of-work provider the review persist runs inside
    /// (`ARCH-EXPLICIT-TX-1`).
    pub uow: Arc<dyn budget_domain::uow::UowProvider>,
    /// How the review advisor is built (mock vs real Gemini) — `AI_MODE`.
    pub advisor_mode: PortfolioAdvisorMode,
    /// The lazy, idempotent DRIP catch-up engine (`docs/DRIP_REALTIME_DESIGN.md
    /// §6`, P7.4). Run during snapshot assembly so opening the app applies any new
    /// dividends once each. `Arc`-shared so the cheap `PortfolioState` clone holds
    /// one engine.
    pub drip: Arc<budget_app_services::DripCatchUpService>,
    /// Optional `SeaORM` handle for per-account portfolio settings (e.g.
    /// `portfolio_account_settings` for 401(k) / payroll contribution estimation).
    /// `Arc`-wrapped so `PortfolioState` stays `Clone` even under the `SeaORM`
    /// `mock` feature. `None` in pure unit-test harnesses that don't mount Postgres.
    pub settings_db: Option<Arc<DatabaseConnection>>,
    /// Server-side Finnhub live WebSocket hub (disabled under mock or when
    /// `FINNHUB_API_KEY` is unset).
    pub live_quotes: Arc<crate::finnhub_ws::FinnhubLiveHub>,
    /// The owner's Gemini model pick per tier (`ai_model_tiers`, m0026,
    /// backlog item 29). `None` in harnesses without Postgres: the tiers then
    /// come from `GEMINI_MODEL_IDS` alone.
    pub model_tiers: Option<Arc<dyn budget_domain::ai_models::ModelTierRepository>>,
}

impl PortfolioState {
    /// Assemble from collaborators (used directly by tests injecting fakes).
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        position_source: Arc<dyn budget_domain::repositories::PositionRepository>,
        balance_source: Arc<dyn budget_domain::repositories::CashBalanceRepository>,
        market: Arc<dyn budget_domain::portfolio::MarketDataProvider>,
        review_runs: Arc<dyn budget_domain::repositories::ReviewRunRepository>,
        uow: Arc<dyn budget_domain::uow::UowProvider>,
        advisor_mode: PortfolioAdvisorMode,
        drip: Arc<budget_app_services::DripCatchUpService>,
    ) -> Self {
        Self {
            position_source,
            balance_source,
            market,
            review_runs,
            uow,
            advisor_mode,
            drip,
            settings_db: None,
            live_quotes: crate::finnhub_ws::FinnhubLiveHub::disabled(),
            model_tiers: None,
        }
    }

    /// Attach the tier-pick repository (backlog item 29).
    #[must_use]
    pub fn with_model_tiers(
        mut self,
        repo: Arc<dyn budget_domain::ai_models::ModelTierRepository>,
    ) -> Self {
        self.model_tiers = Some(repo);
        self
    }

    /// Attach a `DatabaseConnection` for per-account portfolio settings
    /// (`portfolio_account_settings`).
    #[must_use]
    pub fn with_settings_db(mut self, db: DatabaseConnection) -> Self {
        self.settings_db = Some(Arc::new(db));
        self
    }

    /// Attach the live Finnhub WebSocket quote hub and wrap `market` with
    /// [`CachedMarketDataProvider`] so live WS ticks never re-burn REST quota.
    #[must_use]
    pub fn with_live_quotes(mut self, hub: Arc<crate::finnhub_ws::FinnhubLiveHub>) -> Self {
        self.market = Arc::new(crate::finnhub_ws::CachedMarketDataProvider::new(
            Arc::clone(&self.market),
            Arc::clone(&hub),
        ));
        self.live_quotes = hub;
        self
    }

    /// Build the [`GeneratePortfolioReview`] use-case for the chosen `model_id`
    /// (`§Phase 6`, locked decisions #1 + #4).
    ///
    /// On the real path a fresh [`GeminiAdvisor`] is constructed for that exact
    /// model id (the caller has already validated it against the allow-list); on
    /// the mock path the fixture-driven advisor is used (ignoring the model id).
    /// The position/cash repositories are trait-upcast to the read `*Source`
    /// ports the use-case depends on (Rust 1.86+ trait upcasting).
    ///
    /// # Errors
    /// Returns a human error string if the real path's prerequisites are missing
    /// (so the server fn 503s) — a misconfigured prod can never silently mock.
    pub fn build_review_service(
        &self,
        model_id: &str,
    ) -> Result<budget_app_services::GeneratePortfolioReview, String> {
        use budget_domain::portfolio::InvestmentAdvisor;
        use budget_infrastructure::{GeminiAdvisor, MockInvestmentAdvisor};

        let advisor: Arc<dyn InvestmentAdvisor> = match &self.advisor_mode {
            PortfolioAdvisorMode::Mock => Arc::new(MockInvestmentAdvisor::default_mock()),
            PortfolioAdvisorMode::Real { vault } => {
                // A busy chosen model falls back to the ones after it in
                // GEMINI_MODEL_IDS (backlog item 26).
                Arc::new(
                    GeminiAdvisor::new(Arc::clone(vault), model_id.to_owned())
                        .with_fallbacks(&crate::services::portfolio_review::allowed_model_ids()),
                )
            }
        };

        // Trait upcast: PositionRepository: PositionSource and
        // CashBalanceRepository: CashBalanceSource, so the write repos serve as the
        // use-case's read sources without a second handle.
        let positions: Arc<dyn budget_domain::portfolio::PositionSource> =
            Arc::clone(&self.position_source) as Arc<dyn budget_domain::portfolio::PositionSource>;
        let balances: Arc<dyn budget_domain::portfolio::CashBalanceSource> =
            Arc::clone(&self.balance_source)
                as Arc<dyn budget_domain::portfolio::CashBalanceSource>;

        // Wire the DRIP catch-up engine so the AI review grounds against the
        // ESTIMATED current shares WITH the provenance label (§2.5/§8,
        // `BUDGET-AI-1`).
        let service = budget_app_services::GeneratePortfolioReview::new(
            positions,
            balances,
            Arc::clone(&self.market),
            advisor,
            Arc::clone(&self.review_runs),
            Arc::clone(&self.uow),
        )
        .with_drip(Arc::clone(&self.drip));
        // Same-day news (Phase 7) only on the real path: the mock path makes no
        // network calls. It reads the same Finnhub key as the quotes.
        Ok(match &self.advisor_mode {
            PortfolioAdvisorMode::Mock => service,
            PortfolioAdvisorMode::Real { vault } => service.with_news(Arc::new(
                budget_infrastructure::FinnhubNews::new(Arc::clone(vault)),
            )),
        })
    }

    /// Wire the production `PortfolioState` from independent live `SeaORM`
    /// connections, selecting the advisor + market provider + vault by `AI_MODE`
    /// (`§Phase 6`, locked decision #4 — mirrors `PLAID_MODE=mock`).
    ///
    /// - **`AI_MODE=mock`** (explicit opt-in): `MockInvestmentAdvisor` +
    ///   `MockMarketDataProvider` + `InMemorySecretVault`, with a loud `WARN`.
    ///   Zero network. Requires no key.
    /// - **anything else / unset** (default/production): the real market-data
    ///   chain (Finnhub → Stooq → manual) + a real `GeminiAdvisor` (built per
    ///   request) reading its key from `AzureKeyVault`. This real path requires
    ///   `KEY_VAULT_URL` AND a non-empty `GEMINI_MODEL_IDS` resolution; if either
    ///   is missing it returns `Err` (the server edge surfaces a 503) so a
    ///   misconfigured prod can NEVER silently reach the mock.
    ///
    /// # Errors
    /// Returns an error string if the real path is selected but `KEY_VAULT_URL` is
    /// missing/invalid or `GEMINI_MODEL_IDS` resolves to an empty list.
    #[allow(clippy::too_many_arguments)]
    // Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
    #[allow(clippy::too_many_lines)]
    pub fn from_connections(
        positions_db: DatabaseConnection,
        balances_db: DatabaseConnection,
        review_runs_db: DatabaseConnection,
        review_uow_db: DatabaseConnection,
        dividend_cache_db: DatabaseConnection,
        drip_applications_db: DatabaseConnection,
        balances_user_id: budget_domain::ids::UserId,
    ) -> Result<Self, String> {
        use budget_app_services::{DripCatchUpService, DripConfig};
        use budget_domain::auth::SecretVault;
        use budget_domain::portfolio::{DividendSource, MarketDataProvider};
        use budget_domain::repositories::{
            CashBalanceRepository, DividendEventCache, DripApplicationRepository,
            PositionRepository, ReviewRunRepository,
        };
        use budget_domain::uow::UowProvider;
        use budget_infrastructure::{
            AzureKeyVault, ChainDividendSource, ChainMarketDataProvider, EnvSecretVault,
            FinnhubMarketData, InMemorySecretVault, ManualCashBalanceSource, ManualDividendSource,
            ManualPositionSource, ManualPriceSource, MockDividendSource, MockMarketDataProvider,
            PostgresDividendEventCache, PostgresDripApplicationRepository,
            PostgresReviewRunRepository, SeaOrmUowProvider, StooqMarketData, TiingoDividendSource,
            YahooDividendSource,
        };

        let position_source: Arc<dyn PositionRepository> =
            Arc::new(ManualPositionSource::new(positions_db));
        let balance_source: Arc<dyn CashBalanceRepository> =
            Arc::new(ManualCashBalanceSource::new(balances_db, balances_user_id));
        let review_runs: Arc<dyn ReviewRunRepository> =
            Arc::new(PostgresReviewRunRepository::new(review_runs_db));
        let uow: Arc<dyn UowProvider> = Arc::new(SeaOrmUowProvider::new(review_uow_db));

        // Select market provider + advisor mode + dividend source by AI_MODE:
        // - `mock`  -> offline mock advisor/market/dividends (no network, no keys).
        // - `local` -> real Gemini + market/dividend chains backed by `EnvSecretVault`
        //              (`.env` / process env, zero Azure cost; local dev only,
        //              never production; Plaid secrets mechanically forbidden).
        // - unset   -> production path backed by `AzureKeyVault` (`KEY_VAULT_URL`).
        let mode = parse_ai_mode(std::env::var("AI_MODE").ok().as_deref())?;
        let (market, advisor_mode, dividends): (
            Arc<dyn MarketDataProvider>,
            PortfolioAdvisorMode,
            Arc<dyn DividendSource>,
        ) = match mode {
            SelectedAiMode::Mock => {
                tracing::warn!(
                    "AI_MODE=mock — using the LOCAL MockInvestmentAdvisor + \
                     MockMarketDataProvider + MockDividendSource + in-memory secret store \
                     (NO real Gemini / market feed / dividend feed / Key Vault). This is a \
                     local-testing path; it must NEVER be set in production."
                );
                let _mock_vault: Arc<dyn SecretVault> = Arc::new(InMemorySecretVault::new());
                (
                    Arc::new(MockMarketDataProvider::new()),
                    PortfolioAdvisorMode::Mock,
                    Arc::new(MockDividendSource::new()),
                )
            }
            SelectedAiMode::LocalEnv | SelectedAiMode::AzureVault => {
                if crate::services::portfolio_review::allowed_model_ids().is_empty() {
                    return Err("AI real path: GEMINI_MODEL_IDS resolved to an empty \
                                allow-list"
                        .to_owned());
                }
                let vault: Arc<dyn SecretVault> = match mode {
                    SelectedAiMode::LocalEnv => {
                        let has_key =
                            std::env::var("GEMINI_API_KEY").is_ok_and(|v| !v.trim().is_empty());
                        if !has_key {
                            return Err(
                                "AI_MODE=local requires GEMINI_API_KEY to be set in .env or \
                                 the shell environment"
                                    .to_owned(),
                            );
                        }
                        tracing::warn!(
                            "AI_MODE=local — reading Gemini/market API keys from local env \
                             vars (EnvSecretVault, read-only, Plaid forbidden). This is a \
                             local-only path; use Azure Key Vault in production."
                        );
                        Arc::new(EnvSecretVault::from_env())
                    }
                    SelectedAiMode::AzureVault => {
                        let vault_url = std::env::var("KEY_VAULT_URL").map_err(|_| {
                            "AI real path: KEY_VAULT_URL is required (the Gemini/Finnhub API \
                             keys are vault secrets); set AI_MODE=local for local .env or \
                             AI_MODE=mock for offline testing"
                                .to_owned()
                        })?;
                        Arc::new(AzureKeyVault::new(&vault_url).map_err(|e| e.to_string())?)
                    }
                    SelectedAiMode::Mock => unreachable!(),
                };

                // The market-data fallback chain: Finnhub (key from vault) -> Stooq
                // (keyless) -> manual -> None. Runs with NO key (Stooq + manual);
                // the Finnhub key only upgrades to real-time quotes.
                let finnhub: Arc<dyn MarketDataProvider> =
                    Arc::new(FinnhubMarketData::new(Arc::clone(&vault)));
                let stooq: Arc<dyn MarketDataProvider> = Arc::new(StooqMarketData::new());
                let manual: Arc<dyn MarketDataProvider> = Arc::new(ManualPriceSource::new());
                let chain: Arc<dyn MarketDataProvider> =
                    Arc::new(ChainMarketDataProvider::new(vec![finnhub, stooq, manual]));

                // The dividend fallback chain (§6/§7): Tiingo (key from the same vault)
                // -> Yahoo (keyless) -> manual entry. Same resilience shape as the
                // market chain; cached in `dividend_events`.
                let tiingo: Arc<dyn DividendSource> =
                    Arc::new(TiingoDividendSource::new(Arc::clone(&vault)));
                let yahoo: Arc<dyn DividendSource> = Arc::new(YahooDividendSource::new());
                let manual_div: Arc<dyn DividendSource> = Arc::new(ManualDividendSource::new());
                let div_chain: Arc<dyn DividendSource> =
                    Arc::new(ChainDividendSource::new(vec![tiingo, yahoo, manual_div]));

                (chain, PortfolioAdvisorMode::Real { vault }, div_chain)
            }
        };

        // The DRIP catch-up engine (P7.4): the dividend source + a cache repo + a
        // pay-date price source (approximating with the current quote, see
        // `MarketQuotePayDatePriceSource`) + the append-only applications chain +
        // the cash-balance writer (DRIP-off dividends -> account cash,
        // BUDGET-CASH-1).
        let cache: Arc<dyn DividendEventCache> =
            Arc::new(PostgresDividendEventCache::new(dividend_cache_db));
        let applications: Arc<dyn DripApplicationRepository> =
            Arc::new(PostgresDripApplicationRepository::new(drip_applications_db));
        let prices: Arc<dyn budget_app_services::PayDatePriceSource> =
            Arc::new(MarketQuotePayDatePriceSource::new(Arc::clone(&market)));
        let drip = Arc::new(DripCatchUpService::new(
            dividends,
            cache,
            prices,
            applications,
            Arc::clone(&balance_source) as Arc<dyn CashBalanceRepository>,
            DripConfig::default(),
        ));

        Ok(Self::new(
            position_source,
            balance_source,
            market,
            review_runs,
            uow,
            advisor_mode,
            drip,
        ))
    }

    /// Extract the `PortfolioState` from the current server-function request.
    ///
    /// # Errors
    /// Returns a `500` if the extension is absent (wiring fault in `main.rs`).
    pub async fn extract() -> Result<Self, dioxus::prelude::ServerFnError> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        let Extension(state) = FullstackContext::extract::<Extension<Self>, _>()
            .await
            .map_err(|_| dioxus::prelude::ServerFnError::ServerError {
                message: "portfolio state unavailable (wiring fault)".to_owned(),
                code: 500,
                details: None,
            })?;
        Ok(state)
    }
}

// ---------------------------------------------------------------------------
// MarketQuotePayDatePriceSource — the DRIP engine's pay-date price adapter
// ---------------------------------------------------------------------------

/// A [`PayDatePriceSource`](budget_app_services::PayDatePriceSource) that
/// approximates a dividend pay-date price with the market-data chain's CURRENT
/// quote (`docs/DRIP_REALTIME_DESIGN.md §3/§6`, flagged best-effort).
///
/// The catch-up engine needs the per-share price on a dividend pay-date, but the
/// already-built [`MarketDataProvider`](budget_domain::portfolio::MarketDataProvider)
/// chain (Finnhub → Stooq → manual → None) resolves only the current quote, not a
/// historical one. This adapter approximates with the current quote — an explicit,
/// documented best-effort (`ORCH-TRAINING-CUTOFF-1`): the free market chain carries
/// no historical-price endpoint, the design accepts a best-estimate reconciled on
/// each re-upload (§2.1), and the approximation affects only the conservatively
/// buffered, floor-rounded DRIP *accretion* (never the confirmed baseline), which
/// self-corrects when the user re-uploads (§6). When the provider returns
/// `Ok(None)` the event is HELD (no accretion against a missing price, §3). A true
/// historical-price source slots in behind this same port later with no engine
/// change.
///
/// This adapter lives in `budget-ui`'s server-only wiring layer (not
/// `budget-infrastructure`) because it bridges the `budget-app-services`
/// `PayDatePriceSource` port to the infrastructure market chain, and the
/// infrastructure LIBRARY must not depend on `budget-app-services` (the
/// downward-layering edge is dev-only there).
struct MarketQuotePayDatePriceSource {
    market: Arc<dyn budget_domain::portfolio::MarketDataProvider>,
}

impl MarketQuotePayDatePriceSource {
    fn new(market: Arc<dyn budget_domain::portfolio::MarketDataProvider>) -> Self {
        Self { market }
    }
}

#[async_trait::async_trait]
impl budget_app_services::PayDatePriceSource for MarketQuotePayDatePriceSource {
    async fn price_on(
        &self,
        ticker: &budget_domain::portfolio::Ticker,
        _pay_date: chrono::NaiveDate,
    ) -> Result<Option<budget_domain::money::Money>, budget_app_services::error::ServiceError> {
        // A transport error propagates; a `None` quote HOLDS the event (never
        // applied against a missing price, §3).
        let quote = self.market.quote(ticker).await.map_err(|e| {
            budget_app_services::error::ServiceError::AdvisorTransport(e.to_string())
        })?;
        Ok(quote.map(|q| q.price))
    }
}

/// Resolve the startup [`IncomeExpectation`](budget_app_services::IncomeExpectation)
/// for the single provisioned user (`DRIFT_REPORT` MUST-FIX #1).
///
/// Loads [`ConfigDrivenIncomeExpectation`](budget_app_services::ConfigDrivenIncomeExpectation)
/// from `paycheck_repo` when `user_id` is `Some` and a supported
/// `paycheck_config` exists; otherwise logs a warning and falls back safely to
/// [`UnwiredIncomeStub`](budget_app_services::UnwiredIncomeStub) (which fails
/// loud on budgeted-income rollovers).
pub async fn resolve_income_expectation(
    user_id: Option<budget_domain::ids::UserId>,
    paycheck_repo: &dyn budget_domain::repositories::PaycheckConfigRepository,
) -> Arc<dyn budget_app_services::IncomeExpectation> {
    let Some(uid) = user_id else {
        return Arc::new(budget_app_services::UnwiredIncomeStub::new());
    };
    match budget_app_services::ConfigDrivenIncomeExpectation::load(paycheck_repo, uid).await {
        Ok(exp) => Arc::new(exp),
        Err(e) => {
            tracing::warn!(
                "ConfigDrivenIncomeExpectation not loaded ({e}); falling back to \
                 UnwiredIncomeStub (budgeted-income rollovers will fail loud until \
                 paycheck_config is seeded)"
            );
            Arc::new(budget_app_services::UnwiredIncomeStub::new())
        }
    }
}

/// Thread-safe, hot-swappable [`IncomeExpectation`](budget_app_services::IncomeExpectation)
/// wrapper so updating `paycheck_config` in the Settings UI immediately takes
/// effect in both Ledger summaries and month rollover without a server restart
/// (`ORCH-ONE-WAY-DOOR-1`: keeps the sync infallible trait unchanged).
pub struct LiveIncomeExpectation {
    inner: std::sync::RwLock<Arc<dyn budget_app_services::IncomeExpectation>>,
}

impl LiveIncomeExpectation {
    /// Wrap an initial [`IncomeExpectation`](budget_app_services::IncomeExpectation).
    #[must_use]
    pub fn new(initial: Arc<dyn budget_app_services::IncomeExpectation>) -> Self {
        Self {
            inner: std::sync::RwLock::new(initial),
        }
    }

    /// Atomically replace the active expectation (called after saving updated
    /// `paycheck_config`).
    pub fn replace(&self, next: Arc<dyn budget_app_services::IncomeExpectation>) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = next;
    }

    fn current(&self) -> Arc<dyn budget_app_services::IncomeExpectation> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(&*guard)
    }
}

impl budget_app_services::IncomeExpectation for LiveIncomeExpectation {
    fn expected_income(
        &self,
        user: budget_domain::ids::UserId,
        year: i32,
        month: i32,
    ) -> budget_domain::money::Money {
        self.current().expected_income(user, year, month)
    }

    fn is_trustworthy(&self) -> bool {
        self.current().is_trustworthy()
    }
}

/// Server state for budget & income settings server functions (`SPEC §4.8`).
///
/// Holds the [`PaycheckConfigRepository`](budget_domain::repositories::PaycheckConfigRepository)
/// and the shared [`LiveIncomeExpectation`] handle so saving monthly income in
/// the UI updates both Postgres and the live rollover/ledger expectation in one step.
#[derive(Clone)]
pub struct SettingsState {
    /// Persistence for the user's `paycheck_config` row.
    pub paychecks: Arc<dyn budget_domain::repositories::PaycheckConfigRepository>,
    /// Shared hot-swappable income expectation wired into `MonthLifecycleService`.
    pub live_income: Arc<LiveIncomeExpectation>,
    /// Unit-of-work provider for atomic multi-row budget version transitions
    /// (closing previous budget + creating new version + cloning categories).
    pub uow: Arc<dyn budget_domain::uow::UowProvider>,
}

impl SettingsState {
    /// Assemble from repository, shared live income expectation, and `UoW` provider.
    #[must_use]
    pub fn new(
        paychecks: Arc<dyn budget_domain::repositories::PaycheckConfigRepository>,
        live_income: Arc<LiveIncomeExpectation>,
        uow: Arc<dyn budget_domain::uow::UowProvider>,
    ) -> Self {
        Self {
            paychecks,
            live_income,
            uow,
        }
    }

    /// Extract `SettingsState` from the current server-function request.
    ///
    /// # Errors
    /// Returns HTTP 500 when the extension is absent (wiring fault).
    pub async fn extract() -> Result<Self, dioxus::prelude::ServerFnError> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        let Extension(state) = FullstackContext::extract::<Extension<Self>, _>()
            .await
            .map_err(|_| dioxus::prelude::ServerFnError::ServerError {
                message: "settings state unavailable (wiring fault)".to_owned(),
                code: 500,
                details: None,
            })?;
        Ok(state)
    }

    /// Try to extract `SettingsState`, returning `None` when not mounted (e.g.
    /// in isolated unit/integration tests that only mount `MonthViewState`).
    pub async fn try_extract() -> Option<Self> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        FullstackContext::extract::<Extension<Self>, _>()
            .await
            .ok()
            .map(|Extension(state)| state)
    }

    /// Lazily hydrate `live_income` from Postgres for `user_id` if startup
    /// booted without `BUDGET_USER_EMAIL` (still on `UnwiredIncomeStub`).
    pub async fn ensure_loaded(&self, user_id: budget_domain::ids::UserId) {
        use budget_app_services::IncomeExpectation;

        if self.live_income.is_trustworthy() {
            return;
        }
        let loaded = resolve_income_expectation(Some(user_id), self.paychecks.as_ref()).await;
        if loaded.is_trustworthy() {
            self.live_income.replace(loaded);
        }
    }
}

/// Server state for the per-user data-source modes (Ledger / Portfolio Plaid
/// on-off switches, migration m0015).
#[derive(Clone)]
pub struct DataSourceState {
    /// Persistence for the two switches on the `users` row.
    pub modes: Arc<dyn budget_domain::repositories::DataSourceModeRepository>,
}

impl DataSourceState {
    /// Assemble from the repository.
    #[must_use]
    pub fn new(modes: Arc<dyn budget_domain::repositories::DataSourceModeRepository>) -> Self {
        Self { modes }
    }

    /// Try to extract `DataSourceState`, returning `None` when not mounted (e.g. in
    /// isolated integration tests that mount only the triage / month-view states).
    pub async fn try_extract() -> Option<Self> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        FullstackContext::extract::<Extension<Self>, _>()
            .await
            .ok()
            .map(|Extension(state)| state)
    }
}

/// Env var that turns on local passwordless sign-in (`LOCAL_LOGIN=1`).
pub const LOCAL_LOGIN_ENV: &str = "LOCAL_LOGIN";
/// Env var Azure Container Apps sets in every deployed container. Its presence
/// means "deployed": local passwordless sign-in is refused there outright.
pub const DEPLOYED_CONTAINER_ENV: &str = "CONTAINER_APP_NAME";

/// Decide whether local passwordless sign-in is on, from the raw env values.
///
/// On only for an explicit `LOCAL_LOGIN=1` / `true`. Requesting it inside a
/// deployed container (`CONTAINER_APP_NAME` set) is a startup error, so a stray
/// env var can never open a deployed instance.
///
/// # Errors
/// A message when `LOCAL_LOGIN` is requested in a deployed container.
pub fn resolve_local_login(
    local_login: Option<&str>,
    deployed_container: Option<&str>,
) -> Result<bool, String> {
    let requested = matches!(
        local_login
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true")
    );
    let deployed = deployed_container.is_some_and(|v| !v.trim().is_empty());
    if requested && deployed {
        return Err(format!(
            "{LOCAL_LOGIN_ENV} is set inside a deployed container ({DEPLOYED_CONTAINER_ENV}); \
             passwordless sign-in is local-only. Remove {LOCAL_LOGIN_ENV} from the deployment."
        ));
    }
    Ok(requested)
}

/// [`resolve_local_login`] over the process environment.
///
/// # Errors
/// See [`resolve_local_login`].
pub fn local_login_from_env() -> Result<bool, String> {
    resolve_local_login(
        std::env::var(LOCAL_LOGIN_ENV).ok().as_deref(),
        std::env::var(DEPLOYED_CONTAINER_ENV).ok().as_deref(),
    )
}

/// Local passwordless sign-in (`LOCAL_LOGIN=1`): the single provisioned user may
/// start a session with one click, no password or TOTP. Mounted ONLY when the
/// mode is on and `BUDGET_USER_EMAIL` resolved to a user; the server binds to
/// `127.0.0.1` in this mode (see `main.rs`), so only this computer can reach it.
#[derive(Clone)]
pub struct LocalLoginState {
    /// The single user a local sign-in authenticates as.
    pub user_id: budget_domain::ids::UserId,
}

impl LocalLoginState {
    /// Try to extract `LocalLoginState`; `None` when local sign-in is off.
    pub async fn try_extract() -> Option<Self> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        FullstackContext::extract::<Extension<Self>, _>()
            .await
            .ok()
            .map(|Extension(state)| state)
    }
}

/// Pure `AI_MODE` parser so local/mock/production routing is unit-tested
/// without mutating process env (`ORCH-NEW-PATH-TESTS-1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectedAiMode {
    Mock,
    LocalEnv,
    AzureVault,
}

fn parse_ai_mode(raw: Option<&str>) -> Result<SelectedAiMode, String> {
    match raw.map(str::trim) {
        None | Some("" | "azure") => Ok(SelectedAiMode::AzureVault),
        Some("mock") => Ok(SelectedAiMode::Mock),
        Some("local") => Ok(SelectedAiMode::LocalEnv),
        Some(other) => Err(format!(
            "unsupported AI_MODE '{other}' (expected 'mock', 'local', or unset/azure)"
        )),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use budget_domain::enums::{IncomeMode, PaycheckType, SurplusRouting};
    use budget_domain::error::RepositoryError;
    use budget_domain::ids::{PaycheckConfigId, UserId};
    use budget_domain::money::Money;
    use budget_domain::paycheck_config::PaycheckConfig;
    use budget_domain::repositories::PaycheckConfigRepository;
    use budget_domain::uow::UnitOfWork;

    #[test]
    fn local_login_is_opt_in_and_refused_in_a_deployed_container() {
        assert_eq!(resolve_local_login(None, None), Ok(false));
        assert_eq!(resolve_local_login(Some("0"), None), Ok(false));
        assert_eq!(resolve_local_login(Some("yes"), None), Ok(false));
        assert_eq!(resolve_local_login(Some("1"), None), Ok(true));
        assert_eq!(resolve_local_login(Some(" TRUE "), Some("  ")), Ok(true));
        // Not requested: a deployed container is fine.
        assert_eq!(resolve_local_login(None, Some("budget-tracker")), Ok(false));
        // Requested inside a deployed container: startup error, never silently on.
        assert!(resolve_local_login(Some("1"), Some("budget-tracker")).is_err());
    }

    struct FakePaycheckRepo(Option<PaycheckConfig>);

    #[async_trait::async_trait]
    impl PaycheckConfigRepository for FakePaycheckRepo {
        async fn find_for_user(
            &self,
            user_id: UserId,
        ) -> Result<Option<PaycheckConfig>, RepositoryError> {
            Ok(self.0.clone().filter(|c| c.user_id == user_id))
        }

        async fn save(
            &self,
            _config: &PaycheckConfig,
            _uow: Option<&dyn UnitOfWork>,
        ) -> Result<(), RepositoryError> {
            Ok(())
        }
    }

    #[test]
    fn parse_ai_mode_selects_mock_local_and_azure_strictly() {
        assert_eq!(parse_ai_mode(None).unwrap(), SelectedAiMode::AzureVault);
        assert_eq!(parse_ai_mode(Some("")).unwrap(), SelectedAiMode::AzureVault);
        assert_eq!(
            parse_ai_mode(Some("azure")).unwrap(),
            SelectedAiMode::AzureVault
        );
        assert_eq!(parse_ai_mode(Some("mock")).unwrap(), SelectedAiMode::Mock);
        assert_eq!(
            parse_ai_mode(Some(" local ")).unwrap(),
            SelectedAiMode::LocalEnv
        );
        assert!(parse_ai_mode(Some("unknown")).is_err());
    }

    #[tokio::test]
    async fn resolve_income_expectation_loads_config_or_falls_back_safely() {
        let uid = UserId::generate();
        let cfg = PaycheckConfig {
            id: PaycheckConfigId::generate(),
            user_id: uid,
            paycheck_type: PaycheckType::Semimonthly,
            income_mode: IncomeMode::PerPaycheck,
            amount: Some(Money::from_minor(250_000)),
            anchor_date: chrono::NaiveDate::from_ymd_opt(2026, 7, 15).unwrap(),
            surplus_routing: SurplusRouting::ThisMonth,
            smoothing_buffer: Money::ZERO,
            monthly_amount_override: None,
        };

        // Present config -> trustworthy ConfigDrivenIncomeExpectation (2 x $2,500 = $5,000).
        let loaded = resolve_income_expectation(Some(uid), &FakePaycheckRepo(Some(cfg))).await;
        assert!(loaded.is_trustworthy());
        assert_eq!(
            loaded.expected_income(uid, 2026, 7),
            Money::from_minor(500_000)
        );

        // Missing config -> safe fallback to untrustworthy UnwiredIncomeStub.
        let missing = resolve_income_expectation(Some(uid), &FakePaycheckRepo(None)).await;
        assert!(!missing.is_trustworthy());

        // Missing user -> safe fallback to untrustworthy UnwiredIncomeStub.
        let no_user = resolve_income_expectation(None, &FakePaycheckRepo(None)).await;
        assert!(!no_user.is_trustworthy());
    }

    #[test]
    fn live_income_expectation_swaps_atomically() {
        use budget_app_services::{
            IncomeExpectation, SemimonthlyFixedExpectation, UnwiredIncomeStub,
        };

        let uid = UserId::generate();
        let live = LiveIncomeExpectation::new(Arc::new(UnwiredIncomeStub::new()));
        assert!(!live.is_trustworthy());
        assert_eq!(live.expected_income(uid, 2026, 12), Money::ZERO);

        live.replace(Arc::new(SemimonthlyFixedExpectation::new(
            Money::from_minor(300_000),
        )));
        assert!(live.is_trustworthy());
        assert_eq!(
            live.expected_income(uid, 2026, 12),
            Money::from_minor(600_000)
        );
    }
}
