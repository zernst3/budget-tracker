//! The native Axum host wiring for the `budget-ui` fullstack app.
//!
//! Server-only (`cfg(not(target_arch = "wasm32"))`, `PORT-FULLSTACK-1`). This
//! module owns the one-shot startup sequence — DB connections -> migrations ->
//! server state -> Axum router — and exposes it as [`build_router`]. The
//! `budget-server` entry binary (`src/main.rs`) calls it, then binds + serves.
//!
//! One process serves three concerns (`RUST-DIOXUS-11`): it server-renders the
//! initial HTML, serves the hydrating wasm client bundle + static assets, and
//! mounts the server-function endpoints declared in [`crate::services`]
//! (`RUST-DIOXUS-9`). The router is built explicitly here so the server-function
//! plumbing AND the auth gate's wiring are visible at one place.
//!
//! ## Auth wiring (`BUDGET-AUTH-GATE-1`, `SPEC §9.1`, Phase B1)
//!
//! Two layers are mounted around the Dioxus application so they apply to the
//! server-function routes (the server functions extract from the request the
//! layers populate):
//!   1. the [`SessionManagerLayer`](tower_sessions::SessionManagerLayer) over the
//!      **Postgres-backed** session store — secure `HttpOnly` `SameSite=Strict`
//!      cookies that survive scale-to-zero (`build_session_layer`); and
//!   2. an [`Extension`] of [`AppState`](crate::server_state::AppState) — the
//!      user repository + `AuthService` that the
//!      [`require_authed_user`](crate::services::gate::require_authed_user) gate
//!      and the login server function read.
//!
//! With those two layers present,
//! `crate::services::gate::require_authed_user` resolves the authenticated user
//! (or 401s), and every data server function that calls it FIRST is gated by
//! construction.

// The fullstack integration's documented surface uses fallible setup at the app
// edge; anyhow is the binary-edge error type (RUST-DOMAIN-4).
use anyhow::Context;
use axum::Extension;
use axum::response::IntoResponse;
use axum::routing::get;
use dioxus_server::{DioxusRouterExt, ServeConfig};
use sea_orm::{ConnectOptions, Database};

use budget_infrastructure::auth::{SessionLayerConfig, build_session_layer};
use budget_infrastructure::run_pending_migrations;

use crate::server_state::{AppState, MonthViewState, PortfolioState, TriageState};

/// Build an `image/png` response from compiled-in icon bytes (the PWA icons /
/// favicon / install screenshot, served as static routes).
fn png(bytes: &'static [u8]) -> axum::response::Response {
    ([(axum::http::header::CONTENT_TYPE, "image/png")], bytes).into_response()
}

/// Build an `image/jpeg` response for a compiled-in desktop wallpaper.
///
/// The files never change under a given name (a new picture gets a new path),
/// so browsers may keep them for a week without revalidating: they are the
/// largest assets the app serves (`SPIRIT-OPTIMIZE-1`).
fn wallpaper_jpeg(bytes: &'static [u8]) -> axum::response::Response {
    (
        [
            (axum::http::header::CONTENT_TYPE, "image/jpeg"),
            (axum::http::header::CACHE_CONTROL, "public, max-age=604800"),
        ],
        bytes,
    )
        .into_response()
}

/// Build the fully wired Axum router for the budget fullstack app.
///
/// Runs the linear startup sequence (connections -> migrations -> state ->
/// router): opens the Postgres pools, applies pending migrations, builds the
/// session layer + server state (auth / month-view / triage / portfolio), and
/// assembles the Axum router with the SSR + client-bundle + server-function
/// routes (`RUST-DIOXUS-11`) and the auth layers mounted around them.
///
/// The caller (`src/main.rs`) binds the listener and serves this router.
///
/// # Errors
/// Returns an error when `DATABASE_URL` is unset, a database connection or
/// migration fails, or any of the router layers cannot be constructed.
//
// The wiring is a linear sequence (connections -> migrations -> state -> router);
// splitting it would scatter the one-shot startup wiring across helpers without
// making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn build_router() -> anyhow::Result<axum::Router> {
    // The Neon/Postgres connection string is supplied out of band (never
    // committed). CI is expected red until the secret exists (SPEC §12).
    let database_url = std::env::var("DATABASE_URL")
        .context("DATABASE_URL must be set (the Neon Postgres connection string)")?;

    // A connection string helper that keeps the pool modest for a single-user
    // container. The cloud runs one always-on replica against Neon Free, whose
    // compute sleeps after 5 idle minutes and is suspended for the month once
    // 100 CU-hours are used: so the pool keeps no connection open while nobody
    // uses the app (min 0; an idle one closes after 60 s, not sqlx's 10 min).
    let connect = || {
        let mut opts = ConnectOptions::new(database_url.clone());
        opts.max_connections(5)
            .min_connections(0)
            .idle_timeout(std::time::Duration::from_mins(1));
        Database::connect(opts)
    };

    // Primary connection: migrations, the user repository, and the session pool.
    let db = connect().await.context("connecting to the database")?;
    // Secondary connection for the webauthn-credential repository. A separate
    // connection (rather than a clone) keeps the wiring valid even under the
    // SeaORM `mock` feature, where `DatabaseConnection` is not `Clone`.
    let credentials_db = connect()
        .await
        .context("connecting to the database (credentials)")?;

    // Connections for the B4 month-view server functions. Each component gets
    // its own pool handle (same SeaORM `mock`-feature reason as above).
    let months_db = connect()
        .await
        .context("connecting to the database (months)")?;
    let budgets_db = connect()
        .await
        .context("connecting to the database (budgets)")?;
    let txns_db = connect()
        .await
        .context("connecting to the database (transactions)")?;
    let funds_db = connect()
        .await
        .context("connecting to the database (funds)")?;
    let uow_db = connect()
        .await
        .context("connecting to the database (uow)")?;
    let paycheck_config_db = connect()
        .await
        .context("connecting to the database (paycheck config)")?;
    let settings_uow_db = connect()
        .await
        .context("connecting to the database (settings uow)")?;
    let backup_db = connect()
        .await
        .context("connecting to the database (backup fingerprint)")?;
    let data_export_db = connect()
        .await
        .context("connecting to the database (spreadsheet export)")?;
    let data_source_modes_db = connect()
        .await
        .context("connecting to the database (data source modes)")?;

    // Connections for the BACKEND-3 Pull / Pending / triage server functions. Each
    // repository + unit-of-work gets its own pool handle (the SeaORM `mock`-feature
    // `Clone` caveat, as above).
    let triage_txns_db = connect()
        .await
        .context("connecting to the database (triage transactions)")?;
    let triage_funds_db = connect()
        .await
        .context("connecting to the database (triage funds)")?;
    let triage_fund_budgets_db = connect()
        .await
        .context("connecting to the database (triage fund budgets)")?;
    // Month lookups for the triage carryover correction (BUDGET-ROLLOVER-INTEGRITY-1).
    let triage_carryover_months_db = connect()
        .await
        .context("connecting to the database (triage carryover months)")?;
    let triage_fund_uow_db = connect()
        .await
        .context("connecting to the database (triage fund uow)")?;
    let triage_uow_db = connect()
        .await
        .context("connecting to the database (triage uow)")?;
    let triage_plaid_items_db = connect()
        .await
        .context("connecting to the database (triage plaid items)")?;
    let triage_plaid_months_db = connect()
        .await
        .context("connecting to the database (triage plaid months)")?;
    let triage_plaid_users_db = connect()
        .await
        .context("connecting to the database (triage plaid users)")?;
    let triage_plaid_txns_db = connect()
        .await
        .context("connecting to the database (triage plaid transactions)")?;
    let triage_plaid_engine_uow_db = connect()
        .await
        .context("connecting to the database (triage plaid engine uow)")?;
    let triage_plaid_sync_uow_db = connect()
        .await
        .context("connecting to the database (triage plaid sync uow)")?;

    // Connections for the AI Portfolio Insights server functions (positions,
    // cash balances, the review-run audit log, and the review unit of work). Each
    // gets its own pool handle (same SeaORM `mock`-feature `Clone` reason).
    let portfolio_positions_db = connect()
        .await
        .context("connecting to the database (portfolio positions)")?;
    let portfolio_balances_db = connect()
        .await
        .context("connecting to the database (portfolio balances)")?;
    let portfolio_review_runs_db = connect()
        .await
        .context("connecting to the database (portfolio review runs)")?;
    let portfolio_review_uow_db = connect()
        .await
        .context("connecting to the database (portfolio review uow)")?;
    // Phase 7.4: the DRIP catch-up engine's dividend-event cache + append-only
    // applications chain. Each gets its own pool handle (same SeaORM `mock`-feature
    // `Clone` reason).
    let portfolio_dividend_cache_db = connect()
        .await
        .context("connecting to the database (portfolio dividend cache)")?;
    let portfolio_drip_applications_db = connect()
        .await
        .context("connecting to the database (portfolio drip applications)")?;
    let portfolio_settings_db = connect()
        .await
        .context("connecting to the database (portfolio account settings)")?;
    let model_tiers_db = connect()
        .await
        .context("connecting to the database (AI model tiers)")?;

    // Apply pending schema migrations before serving any traffic (idempotent).
    run_pending_migrations(&db)
        .await
        .context("applying pending migrations")?;

    // The session store needs the raw sqlx pool (the tower-sessions store owns +
    // migrates its own table). Pull it out of the SeaORM connection.
    let pool = db.get_postgres_connection_pool().clone();

    // The session layer: Postgres-backed store, secure cookie policy (Secure +
    // HttpOnly + SameSite=Strict). `SECURE_COOKIES=false` opts out of the Secure
    // flag for a local HTTP dev run ONLY; production (HTTPS ingress) keeps the
    // default `true`.
    let secure_cookies = std::env::var("SECURE_COOKIES").map_or(true, |v| v != "false");
    let session_layer = build_session_layer(
        pool,
        &SessionLayerConfig {
            secure: secure_cookies,
        },
    )
    .await
    .context("building the session layer")?;

    // The server-side state the gated server functions read. Building it includes
    // the `webauthn-rs` engine, whose relying-party origin must be a valid URL
    // (`WEBAUTHN_RP_ORIGIN`); a bad value fails startup loudly rather than
    // half-wiring passkeys.
    let state = AppState::from_connections(db, credentials_db)
        .map_err(|e| anyhow::anyhow!("building the webauthn engine: {e}"))?;

    // The two-step sign-in's emailed codes (`LOGIN_CODE_EMAILS` + `MAILGUN_DOMAIN`,
    // or `LOGIN_CODE_DEV_FILE` locally). Misconfigured mail fails startup.
    let challenges_db = connect()
        .await
        .context("connecting to the database (login codes)")?;
    let signin_state = crate::server_state::signin::SigninState::from_env(challenges_db)
        .map_err(|e| anyhow::anyhow!("configuring sign-in codes: {e}"))?;

    // Resolve the single provisioned user once from `BUDGET_USER_EMAIL` (SPEC §9)
    // so both `MonthViewState` (real `ConfigDrivenIncomeExpectation`, DRIFT
    // MUST-FIX #1) and `PortfolioState` bind cleanly to it.
    let single_user = match std::env::var("BUDGET_USER_EMAIL") {
        Ok(email) if !email.trim().is_empty() => {
            match state.users.find_by_email(email.trim()).await {
                Ok(Some(user)) => Some(user),
                Ok(None) => {
                    tracing::warn!(
                        "BUDGET_USER_EMAIL set but no matching user found (provision the user first)"
                    );
                    None
                }
                Err(e) => {
                    tracing::warn!("BUDGET_USER_EMAIL user lookup failed: {e}");
                    None
                }
            }
        }
        _ => {
            tracing::info!(
                "BUDGET_USER_EMAIL not set: portfolio routes stay unmounted and month income \
                 expectation falls back to UnwiredIncomeStub"
            );
            None
        }
    };

    // Local passwordless sign-in resolves to the single user, or stays off.
    let local_login_user =
        if crate::server_state::local_login_from_env().map_err(|e| anyhow::anyhow!(e))? {
            if single_user.is_none() {
                tracing::warn!(
                    "LOCAL_LOGIN=1 but BUDGET_USER_EMAIL did not resolve to a user: \
                 one-click sign-in stays off"
                );
            }
            single_user.as_ref().map(|u| u.id)
        } else {
            None
        };

    // Load the user's real `ConfigDrivenIncomeExpectation` from `paycheck_config`
    // (DRIFT_REPORT MUST-FIX #1), falling back safely to `UnwiredIncomeStub` if
    // no user or paycheck_config exists yet. Wrap in `LiveIncomeExpectation` so
    // editing expected income in the Settings UI updates both Ledger and rollover
    // immediately without a server restart.
    let paycheck_repo: std::sync::Arc<dyn budget_domain::repositories::PaycheckConfigRepository> =
        std::sync::Arc::new(
            budget_infrastructure::PostgresPaycheckConfigRepository::new(paycheck_config_db),
        );
    let initial_income = crate::server_state::resolve_income_expectation(
        single_user.as_ref().map(|u| u.id),
        paycheck_repo.as_ref(),
    )
    .await;
    let live_income = std::sync::Arc::new(crate::server_state::LiveIncomeExpectation::new(
        initial_income,
    ));
    let income_expectation: std::sync::Arc<dyn budget_app_services::IncomeExpectation> =
        std::sync::Arc::clone(&live_income)
            as std::sync::Arc<dyn budget_app_services::IncomeExpectation>;
    let settings_uow: std::sync::Arc<dyn budget_domain::uow::UowProvider> = std::sync::Arc::new(
        budget_infrastructure::SeaOrmUowProvider::new(settings_uow_db),
    );
    let settings_state =
        crate::server_state::SettingsState::new(paycheck_repo, live_income, settings_uow);

    // Per-user Ledger / Portfolio Plaid on-off switches (migration m0015).
    let data_source_state = crate::server_state::DataSourceState::new(std::sync::Arc::new(
        budget_infrastructure::PostgresDataSourceModeRepository::new(data_source_modes_db),
    ));

    // Automated change-detected + manual dated Postgres backups (Google Drive folder).
    let backup_state = crate::backup::BackupState::new(
        backup_db,
        crate::backup::BackupConfig::from_env(database_url.clone()),
    );
    std::sync::Arc::clone(&backup_state.manager).spawn_background_loop();

    // Spreadsheet backup download (backlog item 10): needs no pg_dump, so it
    // works in the cloud image.
    let data_export_state =
        crate::services::data_export::DataExportState::from_connection(data_export_db);

    // Month-view state: repos + lifecycle service for the B4 server functions.
    let month_view_state = MonthViewState::from_connections_with_income(
        months_db,
        budgets_db,
        txns_db,
        funds_db,
        uow_db,
        income_expectation,
    );

    // Triage state: the Pull (Plaid sync) + Pending-inbox + atomic-triage services
    // for the BACKEND-3 server functions. Plaid is wired only when the credentials +
    // Key Vault URL are present in the environment (otherwise Pull 503s, SPEC §6).
    let triage_accounts_db = Database::connect(&database_url)
        .await
        .context("connecting accounts pool for triage")?;
    let triage_accounts: std::sync::Arc<dyn budget_domain::repositories::PlaidItemRepository> =
        std::sync::Arc::new(budget_infrastructure::PostgresPlaidItemRepository::new(
            triage_accounts_db,
        ));
    let triage_state = TriageState::from_connections(
        triage_txns_db,
        triage_funds_db,
        triage_fund_budgets_db,
        triage_carryover_months_db,
        triage_fund_uow_db,
        triage_uow_db,
        triage_plaid_items_db,
        triage_plaid_months_db,
        triage_plaid_users_db,
        triage_plaid_txns_db,
        triage_plaid_engine_uow_db,
        triage_plaid_sync_uow_db,
    )
    .map_err(|e| anyhow::anyhow!("building the triage/plaid state: {e}"))?
    .with_accounts(triage_accounts);

    // Live Finnhub WebSocket hub (free tier: up to 50 symbols, server-side so
    // the key never touches the browser). Disabled under `AI_MODE=mock` or when
    // no key is found (`live_quotes_key`).
    let live_quotes_hub = if std::env::var("AI_MODE").ok().as_deref() == Some("mock") {
        crate::finnhub_ws::FinnhubLiveHub::disabled()
    } else {
        match live_quotes_key().await {
            Some(key) => crate::finnhub_ws::FinnhubLiveHub::spawn(key),
            None => crate::finnhub_ws::FinnhubLiveHub::disabled(),
        }
    };

    // AI Portfolio Insights state (positions / cash / review). The advisor /
    // market / vault selection inside `from_connections` is driven by `AI_MODE`
    // (`mock` | `local` | default Azure Key Vault).
    // The Amazon email route needs the owner too; `single_user` moves below.
    let ingest_user = single_user.as_ref().map(|u| (u.id, u.tracking_start_date));

    let portfolio_state = match single_user {
        Some(user) => match PortfolioState::from_connections(
            portfolio_positions_db,
            portfolio_balances_db,
            portfolio_review_runs_db,
            portfolio_review_uow_db,
            portfolio_dividend_cache_db,
            portfolio_drip_applications_db,
            user.id,
        ) {
            Ok(ps) => Some(
                ps.with_settings_db(portfolio_settings_db)
                    .with_live_quotes(std::sync::Arc::clone(&live_quotes_hub))
                    .with_model_tiers(std::sync::Arc::new(
                        budget_infrastructure::PostgresModelTierRepository::new(model_tiers_db),
                    )),
            ),
            Err(e) => {
                tracing::warn!("AI Portfolio Insights not wired (AI prerequisites missing): {e}");
                None
            }
        },
        None => None,
    };

    // Forwarded Amazon emails (`POST /api/ingest/amazon`): mounted only when the
    // forwarder is configured, the owner resolved and the AI reader is wired.
    let amazon_reader: Option<std::sync::Arc<dyn crate::amazon_ingest::reader::EmailReader>> =
        portfolio_state.as_ref().map(|ps| match &ps.advisor_mode {
            crate::server_state::PortfolioAdvisorMode::Mock => {
                std::sync::Arc::new(crate::amazon_ingest::reader::OfflineReader)
                    as std::sync::Arc<dyn crate::amazon_ingest::reader::EmailReader>
            }
            crate::server_state::PortfolioAdvisorMode::Real { vault } => {
                std::sync::Arc::new(crate::amazon_ingest::reader::GeminiReader {
                    vault: std::sync::Arc::clone(vault),
                    models: crate::services::portfolio_review::allowed_model_ids(),
                })
            }
        });
    let amazon_ingest = match ingest_user {
        Some((user_id, tracking_start_date)) => crate::amazon_ingest::AmazonIngestState::from_env(
            user_id,
            tracking_start_date,
            amazon_reader,
            std::sync::Arc::new(crate::amazon_ingest::ledger::MonthViewLedger::new(
                month_view_state.clone(),
            )),
            Database::connect(&database_url)
                .await
                .context("connecting to the database (Amazon email)")?,
        )
        .map_err(|e| anyhow::anyhow!("configuring the Amazon email route: {e}"))?,
        None => None,
    };
    // Emails saved before this start that were not finished (a redeploy killed
    // their task): ONE query now, then each is scheduled. No timer, no polling,
    // so the database can sleep when nothing is pending.
    if let Some(state) = &amazon_ingest {
        crate::amazon_ingest::worker::spawn_startup_sweep(state.clone());
    }

    // Retirement goals on /account and the once-a-day account snapshot
    // (docs/PORTFOLIO_REVIEW_REDESIGN.md stages 1-2). No background task: the
    // snapshot rides on the portfolio view (budget_app_services::account_snapshots).
    let retirement_state = crate::server_state::retirement::RetirementState::from_connections(
        crate::server_state::retirement::RetirementConnections {
            goals: connect()
                .await
                .context("connecting to the database (retirement goals)")?,
            profiles: connect()
                .await
                .context("connecting to the database (account profiles)")?,
            goals_accounts: connect()
                .await
                .context("connecting to the database (goals accounts)")?,
            positions: connect()
                .await
                .context("connecting to the database (goals positions)")?,
            snapshots: connect()
                .await
                .context("connecting to the database (account snapshots)")?,
            snapshot_reads: connect()
                .await
                .context("connecting to the database (account snapshot reads)")?,
            snapshot_accounts: connect()
                .await
                .context("connecting to the database (snapshot accounts)")?,
        },
    );

    // Build the Axum router: SSR + static client bundle + server-function
    // endpoints (RUST-DIOXUS-11), then mount the auth layers AROUND it so they
    // apply to the server-function routes too. `crate::App` is the single shared
    // root component (RUST-DIOXUS-16).
    //
    // PWA static assets (manifest.json, service-worker.js, app.css) are served as
    // compiled-in static routes (the bytes are `include_str!`'d at build time).
    let config = ServeConfig::new();
    let router = axum::Router::new()
        // PWA manifest and service worker (Phase B3: installable PWA shell)
        .route(
            "/manifest.json",
            get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    include_str!("../static/manifest.json"),
                )
                    .into_response()
            }),
        )
        .route(
            "/service-worker.js",
            get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/javascript")],
                    include_str!("../static/service-worker.js"),
                )
                    .into_response()
            }),
        )
        // Global stylesheet (FE3: consistent spacing, nav, currency, group-header)
        .route(
            "/app.css",
            get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    // mobile.css is the phone-width layer; appended so it
                    // wins the cascade over app.css on equal specificity.
                    // xp.css + xp-taskbar.css (the Windows XP look) come
                    // last so they win over both.
                    concat!(
                        include_str!("../static/app.css"),
                        "\n",
                        include_str!("../static/mobile.css"),
                        "\n",
                        include_str!("../static/xp.css"),
                        "\n",
                        include_str!("../static/xp-taskbar.css")
                    ),
                )
                    .into_response()
            }),
        )
        // PWA icons + favicon + install screenshot (Phase B3). Compiled-in as
        // static bytes so they are served identically in dev (`dx serve`) and the
        // production `budget-server` host — the manifest references each of these
        // paths, so a missing route is a console 404 + a broken install icon.
        .route(
            "/icons/icon-192x192.png",
            get(|| async { png(include_bytes!("../static/icons/icon-192x192.png")) }),
        )
        .route(
            "/icons/icon-512x512.png",
            get(|| async { png(include_bytes!("../static/icons/icon-512x512.png")) }),
        )
        .route(
            "/icons/maskable-icon-192x192.png",
            get(|| async { png(include_bytes!("../static/icons/maskable-icon-192x192.png")) }),
        )
        .route(
            "/icons/maskable-icon-512x512.png",
            get(|| async { png(include_bytes!("../static/icons/maskable-icon-512x512.png")) }),
        )
        .route(
            "/icons/screenshot-540x720.png",
            get(|| async { png(include_bytes!("../static/icons/screenshot-540x720.png")) }),
        )
        .route(
            "/icons/favicon-32x32.png",
            get(|| async { png(include_bytes!("../static/icons/favicon-32x32.png")) }),
        )
        // Desktop wallpaper for the XP theme (xp.css): "Bliss Neue" by
        // ThioJoe, CC BY-NC 4.0, resized; credited in the Start menu
        // (components/nav.rs). 1920 for 1x screens, 3840 for 2x, and a
        // portrait crop for phones.
        .route(
            "/wallpaper/bliss-neue-1920.jpg",
            get(|| async {
                wallpaper_jpeg(include_bytes!("../static/wallpaper/bliss-neue-1920.jpg"))
            }),
        )
        .route(
            "/wallpaper/bliss-neue-3840.jpg",
            get(|| async {
                wallpaper_jpeg(include_bytes!("../static/wallpaper/bliss-neue-3840.jpg"))
            }),
        )
        .route(
            "/wallpaper/bliss-neue-phone.jpg",
            get(|| async {
                wallpaper_jpeg(include_bytes!("../static/wallpaper/bliss-neue-phone.jpg"))
            }),
        )
        .route(
            "/favicon.ico",
            get(|| async { png(include_bytes!("../static/icons/favicon-32x32.png")) }),
        )
        // Authenticated SSE stream for live Finnhub WebSocket quote ticks.
        .route(
            "/api/quotes/stream",
            get(crate::finnhub_ws::sse_quotes_handler),
        )
        // Quietly accept Dioxus's debug hot-reload probe (`/_dioxus`) when running
        // the compiled debug binary directly so DevTools stays free of WS errors.
        .route("/_dioxus", get(crate::finnhub_ws::noop_dev_ws))
        // Mailgun's inbound route for forwarded Amazon emails. Outside sign-in;
        // the handler checks Mailgun's signature and the sender itself, and
        // answers 404 unless `AmazonIngestState` is mounted below.
        .route(
            "/api/ingest/amazon",
            axum::routing::post(crate::amazon_ingest::handle),
        )
        // Dioxus fullstack app: SSR HTML + client bundle + server functions
        .serve_dioxus_application(config, crate::App)
        // Revalidate unversioned WASM/JS bundles on reload so browsers never
        // stay pinned to a stale client bundle after a rebuild (ARCH-MIDDLEWARE-FIRST-1).
        .layer(axum::middleware::from_fn(revalidate_wasm_assets))
        // Body limit (ARCH-MIDDLEWARE-FIRST-1, ARCH-BOUNDARY-VALIDATION-1):
        // Axum's 2 MiB default would silently reject multi-file CSV uploads
        // up to our 10 MiB combined limit (+ JSON escaping overhead).
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
        // Layer order: session layer first (populates `Session` extension),
        // then state extensions. All extensions are visible to server-
        // function handlers downstream.
        .layer(Extension(live_quotes_hub))
        .layer(Extension(backup_state))
        .layer(Extension(data_export_state))
        .layer(Extension(settings_state))
        .layer(Extension(data_source_state))
        .layer(Extension(retirement_state))
        .layer(Extension(triage_state))
        .layer(Extension(month_view_state))
        .layer(Extension(state))
        .layer(Extension(signin_state))
        .layer(session_layer);

    let router = match amazon_ingest {
        Some(state) => router.layer(Extension(state)),
        None => router,
    };

    // Mount the AI Portfolio Insights state only when it resolved (see above).
    let router = match portfolio_state {
        Some(ps) => router.layer(Extension(ps)),
        None => router,
    };

    // Local passwordless sign-in (`LOCAL_LOGIN=1`): mounted only when requested,
    // not in a deployed container (startup error), and the single user resolved.
    // `main.rs` binds 127.0.0.1 in this mode so only this computer can reach it.
    let router = match local_login_user {
        Some(user_id) => {
            tracing::warn!(
                "LOCAL_LOGIN=1 — passwordless one-click sign-in is ON for the single \
                 user. Local use only; never set this in a deployment."
            );
            router.layer(Extension(crate::server_state::LocalLoginState { user_id }))
        }
        None => router,
    };

    Ok(router)
}

/// Returns `true` for unversioned frontend assets that must revalidate on
/// reload (`Cache-Control: no-cache`) so rebuilds take effect immediately.
#[must_use]
fn is_no_cache_asset_path(path: &str) -> bool {
    path == "/app.css"
        || path == "/service-worker.js"
        || path.starts_with("/wasm/")
        || path.starts_with("/assets/")
}

/// Ensure unversioned `/app.css`, `/service-worker.js`, `/wasm/*`, and
/// `/assets/*` client assets always carry `Cache-Control: no-cache` in one
/// middleware (`ARCH-MIDDLEWARE-FIRST-1`).
async fn revalidate_wasm_assets(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let should_revalidate = is_no_cache_asset_path(req.uri().path());
    let mut res = next.run(req).await;
    if should_revalidate {
        res.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-cache"),
        );
    }
    res
}

/// The Finnhub key for the live 1-second quote feed: `FINNHUB_API_KEY` when set
/// (local `.env`), else the same `finnhub-api-key` Key Vault secret the
/// market-data provider reads (`KEY_VAULT_URL`, the cloud). Before this, the
/// cloud app had no `FINNHUB_API_KEY`, so the live feed never started there
/// and the Portfolio page fell back to a once-a-minute refresh.
///
/// Never logs the key; a missing key or vault error only disables the feed.
async fn live_quotes_key() -> Option<String> {
    use budget_domain::auth::SecretVault;

    if let Some(key) = std::env::var("FINNHUB_API_KEY")
        .ok()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
    {
        tracing::info!("live quotes: Finnhub key from the environment");
        return Some(key);
    }
    let url = std::env::var("KEY_VAULT_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())?;
    let vault = match budget_infrastructure::auth::AzureKeyVault::new(&url) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("live quotes off: Key Vault init failed: {e}");
            return None;
        }
    };
    match vault
        .get_secret(budget_infrastructure::FINNHUB_API_KEY_SECRET)
        .await
    {
        Ok(key) if !key.trim().is_empty() => {
            tracing::info!("live quotes: Finnhub key from Key Vault");
            Some(key.trim().to_owned())
        }
        Ok(_) => {
            tracing::warn!("live quotes off: the Key Vault Finnhub secret is empty");
            None
        }
        Err(e) => {
            tracing::warn!("live quotes off: could not read the Finnhub key from Key Vault: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_no_cache_asset_path;

    #[test]
    fn no_cache_asset_matcher_covers_unversioned_shell_and_wasm_paths() {
        assert!(is_no_cache_asset_path("/app.css"));
        assert!(is_no_cache_asset_path("/service-worker.js"));
        assert!(is_no_cache_asset_path("/wasm/budget-server.js"));
        assert!(is_no_cache_asset_path("/wasm/budget-server_bg.wasm"));
        assert!(is_no_cache_asset_path("/assets/app.css"));
        assert!(!is_no_cache_asset_path("/budget"));
        assert!(!is_no_cache_asset_path("/api/health"));
    }
}
