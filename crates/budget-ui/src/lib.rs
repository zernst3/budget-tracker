//! `budget-ui` — the Dioxus 0.7 fullstack application crate.
//!
//! This crate is the single shared `App` for both the native server target
//! (SSR host + server-function handlers) and the `web` wasm32 target (the
//! hydrating client bundle), per `RUST-DIOXUS-16` / `PORT-FULLSTACK-1`. The same
//! crate ALSO produces the native `budget-server` entry binary (`src/main.rs`)
//! that mounts the Axum router serving all three concerns from one process
//! (`RUST-DIOXUS-11`), plus the admin CLIs. Per-target code is gated by
//! `cfg(target_arch = "wasm32")` / `cfg(not(target_arch = "wasm32"))`, not a
//! Cargo feature, so a single `dx serve` builds BOTH targets and the server-only
//! deps stay out of the wasm graph.
//!
//! ## Organization (`RUST-DIOXUS-1`)
//!
//! Source is split by file role, not by feature:
//! - [`views`] — page-level components, one per route.
//! - [`components`] — reusable primitives composed by views.
//! - [`services`] — server-function wrappers (`RUST-DIOXUS-9`): the client-side
//!   call and the server-side handler are generated from one definition; the
//!   server body runs in the app-services layer (the `#[server]` macro gates it
//!   on `cfg(feature = "server")`; the heavy server deps it reaches live in the
//!   not-wasm32 target block so the wasm graph stays clean, PORT-FULLSTACK-1).
//!
//! The central [`Route`] enum lives here at the crate root.
//!
//! ## PWA (Phase B3)
//!
//! The app is an installable PWA: a manifest (`/manifest.json`) declares the app
//! name, icons, and standalone display mode so it installs to the phone home
//! screen. A thin service worker (`/service-worker.js`) caches the app shell
//! (HTML, manifest, static assets) for faster cold starts on repeat visits.
//! **NOT offline-first** — the budget app is server-backed and requires the DB.
//! The service worker uses network-first for the shell and cache-first for
//! versioned assets; API responses are never cached.

#![warn(missing_docs)]

pub mod components;
pub mod services;
pub mod views;

// The server-side application state (repositories + AuthService) the gated
// server functions read. Server-only (`#[cfg(feature = "server")]`, matching the
// gating the `#[server]` macro emits): it pulls the app-services + infrastructure
// stack, which must never enter the wasm32 client graph (`RUST-DIOXUS-16`). The
// heavy deps it uses live in the not-wasm32 target block, so the wasm graph stays
// clean regardless; the feature gate just strips the server bodies on the client.
// The `budget-server` host builds it and mounts it as an Axum `Extension` layer.
// `POST /api/ingest/amazon`: Mailgun's inbound route for forwarded Amazon
// emails (`docs/AMAZON_EMAIL_INGEST.md`). Server-only, like `backup`.
#[cfg(feature = "server")]
pub mod amazon_ingest;
#[cfg(feature = "server")]
pub mod backup;
#[cfg(feature = "server")]
pub mod finnhub_ws;

#[cfg(feature = "server")]
pub mod server_state;

// The native Axum host wiring (connections -> migrations -> state -> router).
// Server-only (`#[cfg(feature = "server")]`): it pulls the Axum + Dioxus server
// runtime + the persistence stack, none of which may enter the wasm32 client
// graph. The `budget-server` entry binary (`src/main.rs`) calls
// [`server::build_router`]; integration tests can too.
#[cfg(feature = "server")]
pub mod server;

use dioxus::prelude::*;

use views::{
    AccountView, CashFlowView, DesktopView, LedgerView, Login, PendingView, PortfolioReviewView,
};

/// The application route table.
///
/// A central `Routable` enum (`RUST-DIOXUS-1`). Page-level views compose
/// primitives; primitives never compose views. `Login` is the public entry (no
/// public signup, `BUDGET-AUTH-GATE-1` — only a login), and `LedgerView` is the
/// authenticated month-ledger screen (`SPEC §7`).
#[derive(Routable, Clone, PartialEq)]
pub enum Route {
    /// The login page — the only unauthenticated affordance.
    #[route("/")]
    Login {},
    /// Authenticated shell: probes the session on mount/navigation and signs
    /// out automatically when the server returns HTTP 401 (e.g. past 24 hours).
    #[layout(AuthedLayout)]
    /// The empty XP desktop after sign-in: wallpaper, Start and the clock, with
    /// no window open (`components::desktop`). Pages open from the Start menu
    /// as windows.
    #[route("/desktop")]
    DesktopView {},
    /// The authenticated month-ledger view (`SPEC §7`).
    #[route("/budget")]
    LedgerView {},
    /// The authenticated Cash flow page: bank balances, this month's cash
    /// movement, and expected cash once pending charges clear (read-only).
    #[route("/cash-flow")]
    CashFlowView {},
    /// The authenticated Pending triage inbox + Pull (`SPEC §7`): the transaction
    /// intake screen where newly-pulled settled transactions get category +
    /// comment + one of the three `SPEC §4.9` treatments.
    #[route("/pending")]
    PendingView {},
    /// The authenticated AI Portfolio Insights screen
    /// (`docs/AI_FEATURE_DESIGN.md §Phase 2`): read-only holdings + cash
    /// balances + the reserved-buffer subtotal. Priced snapshot + review insights
    /// land in later phases.
    #[route("/portfolio")]
    PortfolioReviewView {},
    /// The authenticated account & security screen (`SPEC §9.1`): displays the
    /// current TOTP second factor as a QR code so the user can add another
    /// authenticator device.
    #[route("/account")]
    AccountView {},
}

/// Shared session guard provided by [`AuthedLayout`]: flips `signing_out` so
/// `AuthedLayout` itself runs the logout + redirect in its own effect scope
/// (never cancelled when child views unmount).
#[derive(Clone, Copy)]
pub struct SessionGuard {
    signing_out: Signal<bool>,
}

impl SessionGuard {
    /// Whether an automatic sign-out redirect is already in progress.
    #[must_use]
    pub fn is_signing_out(&self) -> bool {
        (self.signing_out)()
    }

    /// If `err` is HTTP `401 Unauthorized`, signal [`AuthedLayout`] to clear
    /// open desktop windows, destroy the server session, and replace the route
    /// with `Route::Login {}`. Returns `true` when `err` was a `401`.
    pub fn sign_out_if_unauthorized(&mut self, err: &ServerFnError) -> bool {
        if !services::is_unauthorized_error(err) {
            return false;
        }
        if !*self.signing_out.peek() {
            self.signing_out.set(true);
        }
        true
    }
}

/// Read the [`SessionGuard`] provided by [`AuthedLayout`].
#[must_use]
pub fn use_session_guard() -> SessionGuard {
    use_context::<SessionGuard>()
}

/// Layout wrapping every authenticated route: probes [`services::current_user`]
/// on mount and route change so refreshing or navigating past the 24-hour
/// session window signs out automatically instead of leaving the user stuck on
/// `401 unauthorized` error screens.
#[component]
fn AuthedLayout() -> Element {
    let signing_out = use_signal(|| false);
    let mut desktop = components::desktop::use_desktop();
    let nav = use_navigator();
    let guard = use_context_provider(|| SessionGuard { signing_out });
    let route = use_route::<Route>();

    // Run logout + redirect inside `AuthedLayout`'s own effect scope so
    // unmounting `Outlet::<Route>` (child views) cannot cancel the redirect.
    use_effect(move || {
        if signing_out() {
            desktop.clear();
            spawn(async move {
                let _ = services::logout().await;
                nav.replace(Route::Login {});
            });
        }
    });

    use_effect(move || {
        let _ = route;
        let mut g = guard;
        spawn(async move {
            if let Err(err) = services::current_user().await {
                let _ = g.sign_out_if_unauthorized(&err);
            }
        });
    });

    // Automatic client-side sign-out after 15 minutes of user inactivity
    // (paired with the authoritative server-side 15-minute idle check in
    // `signed_in_user`). Also checks wall-clock elapsed time on
    // `visibilitychange` so waking a sleeping laptop/phone signs out at once.
    #[cfg(target_arch = "wasm32")]
    {
        let mut idle_signing_out = signing_out;
        use_effect(move || {
            let idle_ms = budget_domain::login_code::SESSION_IDLE_MINUTES * 60 * 1000;
            spawn(async move {
                let script = format!(
                    r"
                    (() => {{
                        const IDLE_MS = {idle_ms};
                        let lastActive = Date.now();
                        let done = false;
                        const events = ['pointerdown', 'keydown', 'touchstart', 'scroll', 'mousemove'];
                        const touch = () => {{ lastActive = Date.now(); }};
                        const cleanup = () => {{
                            for (const ev of events) window.removeEventListener(ev, touch, true);
                            document.removeEventListener('visibilitychange', check);
                            clearInterval(timer);
                        }};
                        const check = () => {{
                            if (done) return;
                            if (Date.now() - lastActive >= IDLE_MS) {{
                                done = true;
                                cleanup();
                                dioxus.send('idle');
                            }}
                        }};
                        for (const ev of events) window.addEventListener(ev, touch, {{ passive: true, capture: true }});
                        document.addEventListener('visibilitychange', check);
                        const timer = setInterval(check, 15000);
                    }})();
                    "
                );
                let mut eval = dioxus::document::eval(&script);
                if let Ok(val) = eval.recv::<String>().await
                    && val == "idle"
                    && !*idle_signing_out.peek()
                {
                    idle_signing_out.set(true);
                }
            });
        });
    }

    if guard.is_signing_out() {
        return rsx! {
            main { class: "page-content",
                p { class: "loading-text", role: "status", "Session expired — signing out…" }
            }
        };
    }

    rsx! { Outlet::<Route> {} }
}

/// The root application component, shared by the server (SSR) and web (hydrate)
/// targets. Mounts the router; cross-tree context providers (`AuthContext`,
/// etc., `RUST-DIOXUS-4`) attach here as the app grows past the scaffold.
///
/// **PWA metadata** (Phase B3): wires the manifest link and service-worker
/// registration into the document head. The manifest allows the app to install
/// to the phone home screen; the service worker caches the app shell for faster
/// cold starts on repeat visits. See the crate-level docs for the thin service
/// worker implementation (app-shell caching only, NOT offline-first).
#[component]
#[must_use]
pub fn App() -> Element {
    // Register the service worker (client-side only, wasm32 target).
    // This runs once on app load and is a no-op if the worker is already registered.
    #[cfg(target_arch = "wasm32")]
    {
        use dioxus::prelude::use_effect;

        // Use a captured unit closure to fire once on mount.
        use_effect(|| {
            // Safe to call on wasm32; the promise is unresolved on the server
            // and never awaited there, so this compiles but has no runtime effect.
            // `register` returns a `Promise`; we fire-and-forget it.
            // The `let _ =` suppresses the unused-value lint.
            if let Some(w) = web_sys::window() {
                let _promise = w
                    .navigator()
                    .service_worker()
                    .register("/service-worker.js");
            }
        });
    }

    // Phone-width "Key columns" setting (RUST-DIOXUS-4): one context for every
    // wide table. Its class on the root div drives the CSS column collapse.
    let key_cols = components::key_columns::use_key_columns_provider();
    // The XP desktop's open windows (RUST-DIOXUS-4), restored on reload.
    let _desktop = components::desktop::use_desktop_provider();
    let root_class = if (key_cols.enabled)() {
        components::key_columns::ROOT_CLASS
    } else {
        ""
    };

    rsx! {
        // Document head metadata for the PWA (manifest link, theme color, icons).
        // These render in the HTML <head> on SSR and are preserved on hydration.
        document::Link { rel: "manifest", href: "/manifest.json" }
        // Favicon + iOS home-screen icon (served as compiled-in static routes).
        document::Link { rel: "icon", r#type: "image/png", href: "/icons/favicon-32x32.png" }
        document::Link { rel: "apple-touch-icon", href: "/icons/icon-192x192.png" }
        // Global stylesheet (FE3): consistent spacing, nav, currency, group-header.
        // Served by the Axum host as a compiled-in static route (/app.css).
        document::Link { rel: "stylesheet", href: "/app.css" }
        document::Meta { name: "theme-color", content: "#245edc" }
        // The standard installability hint (the modern replacement for the
        // deprecated `apple-mobile-web-app-capable`, which is kept alongside it
        // only for older iOS Safari).
        document::Meta { name: "mobile-web-app-capable", content: "yes" }
        document::Meta { name: "apple-mobile-web-app-capable", content: "yes" }
        document::Meta { name: "apple-mobile-web-app-status-bar-style", content: "default" }
        document::Meta { name: "apple-mobile-web-app-title", content: "Budget" }

        // Router mounts the page views.
        div { class: "{root_class}", Router::<Route> {} }
    }
}
