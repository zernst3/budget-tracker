//! The Portfolio Insights view (`docs/AI_FEATURE_DESIGN.md §Phase 2`/`§Phase 6`,
//! `RUST-DIOXUS-1`).
//!
//! Phase 2 rendered a read-only view of the user's manually-entered holdings and
//! cash balances. Phase 6 adds the AI review surface:
//!
//! - a model-id **dropdown** sourced from the gated [`list_models`] server fn
//!   (the configurable allow-list, locked decision #1);
//! - a read-only **chorale [`Table`]** of the priced positions from the grounding
//!   snapshot (`RUST-DIOXUS-6`: data via `use_resource`);
//! - a **"Run Review"** button, disabled while a run is in flight (debounce
//!   against double-submit);
//! - **insight cards** per recommendation, each with its validation badge, the
//!   per-claim badges, the model's confidence indicator, and any deterministic
//!   tax note; and
//! - the standing **not-financial-advice disclaimer** ([`PORTFOLIO_REVIEW_DISCLAIMER`]),
//!   always rendered on a result.
//!
//! Every validation badge / reason / subject string is rendered SERVER-SIDE
//! (`RUST-DIOXUS-10`); this view only displays the human strings the DTO carries.
//!
//! ## Money representation (`BUDGET-MONEY-1`)
//!
//! The DTOs carry exact decimal STRINGS; this view renders them verbatim and does
//! NO float math. The only display-side arithmetic is the reserved-buffer
//! subtotal, summed exactly via `rust_decimal::Decimal` (never `f64`).
//!
//! [`PORTFOLIO_REVIEW_DISCLAIMER`]: crate::services::portfolio_review::PORTFOLIO_REVIEW_DISCLAIMER

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use dioxus::prelude::*;
use rust_decimal::Decimal;

use crate::Route;
use crate::components::{KeyColumnsToggle, NavBar, WindowControls};
use crate::services::plaid_vault_sync::{plaid_vault_sync_status, sync_plaid_vault_accounts};
use crate::services::portfolio_assistant::{
    PortfolioActionDto, PortfolioAssistantProposalDto, confirm_portfolio_action,
    propose_portfolio_action,
};
use crate::services::portfolio_payroll::{
    AccountConfigUpdateDto, BrokerageConnectionDto, PayrollContributionSettingDto,
    apply_pending_payroll_contributions, get_brokerage_connections,
    get_payroll_contribution_settings, save_portfolio_account_configs, start_brokerage_reauth,
};
use crate::services::portfolio_review::{
    AccountSummaryRowDto, CashBalanceDto, PortfolioSnapshotDto, PositionDto, PricedPositionDto,
    RecommendationDto, ReviewResultDto, ReviewTerminalStateDto, ValidationBadgeDto,
    list_cash_balances, list_models, list_past_reviews, list_positions, open_past_review,
    portfolio_snapshot, run_review,
};
use crate::services::{get_data_source_modes, logout};
use crate::views::PortfolioIntakePanel;
use crate::views::data_source_toggle::{DataSourceSurface, DataSourceToggle};
use crate::views::held_money::HeldMoney;

/// Which view is currently displayed in the single unified `/portfolio` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortfolioTableView {
    /// One row per account with rolled-up value, daily change, unrealized G/L,
    /// adjusted cost, and dividend yield (Quantity omitted).
    Aggregate,
    /// Per-holding Morgan Stanley-style detail grouped under collapsible
    /// account headers.
    Holdings,
    /// One row per account for Source Mode (Local CSV/Estimation vs Via API),
    /// Account DRIP, and Auto 401(k)/Payroll settings with a single Save button.
    Configurations,
}

/// The Portfolio Insights page — single unified table with 3 view-switcher
/// buttons (`Aggregate Account Summary`, `Holdings`, `Configurations`), compact
/// Net Worth / Available Cash KPI bar, and toggleable Import & AI Review panels.
#[component]
#[must_use]
pub fn PortfolioReviewView() -> Element {
    let mut positions = use_resource(move || async move { list_positions().await });
    let mut balances = use_resource(move || async move { list_cash_balances().await });
    let snapshot = use_resource(move || async move { portfolio_snapshot().await });
    let mut models = use_resource(move || async move { list_models().await });
    let payroll_settings =
        use_resource(move || async move { get_payroll_contribution_settings().await });
    let mut connections = use_resource(move || async move { get_brokerage_connections().await });
    let plaid_status = use_resource(move || async move { plaid_vault_sync_status().await });
    let mut plaid_syncing = use_signal(|| false);
    // Portfolio data source (m0015): CSV / estimation vs Plaid.
    let mut data_modes = use_resource(move || async move { get_data_source_modes().await });
    let current_modes = match &*data_modes.read() {
        Some(Ok(m)) => Some(*m),
        _ => None,
    };
    let portfolio_plaid = current_modes.is_some_and(|m| m.portfolio_plaid);

    let mut active_view = use_signal(|| PortfolioTableView::Aggregate);
    let mut show_import = use_signal(|| false);
    let mut show_ai_review = use_signal(|| false);
    #[allow(unused_mut)]
    let mut live_stream_active = use_signal(|| false);
    let mut live_paused = use_signal(|| false);
    let mut cached_snapshot = use_signal(|| None::<PortfolioSnapshotDto>);
    #[allow(unused_mut)]
    let mut live_refresh_in_flight = use_signal(|| false);
    let mut reauth_notice = use_signal(|| None::<String>);

    // Keep the most recent resolved snapshot in state so 1-second live refreshes
    // update numbers smoothly in-place without flashing "Loading…".
    use_effect(move || {
        if let Some(Ok(fresh)) = &*snapshot.read() {
            cached_snapshot.set(Some(fresh.clone()));
        }
    });

    // Continuous live quote updates via authenticated SSE (`/api/quotes/stream`,
    // backed by the server-side Finnhub WebSocket) with a 60s fallback refresh
    // when markets are closed.
    //
    // Uses `.peek()` (never `.read()`) so `use_future` never re-subscribes or
    // opens duplicate `EventSource` connections, and uses a non-cancelling
    // `spawn` guarded by `live_refresh_in_flight` so incoming 1-second ticks
    // never abort an in-flight cold-cache `portfolio_snapshot()` call.
    #[cfg(target_arch = "wasm32")]
    use_future(move || async move {
        let mut ev = dioxus::document::eval(
            r#"
            const es = new EventSource('/api/quotes/stream');
            es.addEventListener('status', (e) => {
                dioxus.send(e.data === 'live' ? 'status:live' : 'status:polling');
            });
            es.addEventListener('tick', () => {
                dioxus.send('tick');
            });
            const timer = setInterval(() => {
                dioxus.send('poll');
            }, 60000);
            await new Promise(() => {});
            clearInterval(timer);
            es.close();
            "#,
        );
        while let Ok(msg) = ev.recv::<String>().await {
            match msg.as_str() {
                "status:live" => live_stream_active.set(true),
                "status:polling" => live_stream_active.set(false),
                "tick" | "poll" => {
                    if !*live_paused.peek()
                        && cached_snapshot.peek().is_some()
                        && !*live_refresh_in_flight.peek()
                    {
                        live_refresh_in_flight.set(true);
                        spawn(async move {
                            if let Ok(fresh) = portfolio_snapshot().await
                                && !*live_paused.peek()
                            {
                                cached_snapshot.set(Some(fresh));
                            }
                            live_refresh_in_flight.set(false);
                        });
                    }
                }
                _ => {}
            }
        }
    });

    let page_nav = use_navigator();
    let mut session_guard = crate::use_session_guard();
    use_effect(move || {
        if let Some(Err(ref e)) = *snapshot.read() {
            let _ = session_guard.sign_out_if_unauthorized(e);
        }
        if let Some(Err(ref e)) = *positions.read() {
            let _ = session_guard.sign_out_if_unauthorized(e);
        }
    });
    let on_signout = move |()| {
        spawn(async move {
            let _ = logout().await;
            page_nav.push(Route::Login {});
        });
    };

    let cash_rows: Vec<CashBalanceDto> = match &*balances.read() {
        Some(Ok(rows)) => rows.clone(),
        _ => Vec::new(),
    };

    let pos_rows: Vec<PositionDto> = match &*positions.read() {
        Some(Ok(rows)) => rows.clone(),
        _ => Vec::new(),
    };
    let cash_summary = summarize_cash_balances_split(&cash_rows, &pos_rows);
    let snap_opt: Option<PortfolioSnapshotDto> =
        cached_snapshot
            .read()
            .clone()
            .or_else(|| match &*snapshot.read() {
                Some(Ok(s)) => Some(s.clone()),
                _ => None,
            });
    let settings_rows: Vec<PayrollContributionSettingDto> = match &*payroll_settings.read() {
        Some(Ok(s)) => s.clone(),
        _ => Vec::new(),
    };
    let attention_conns: Vec<BrokerageConnectionDto> = match &*connections.read() {
        Some(Ok(list)) => list
            .iter()
            .filter(|c| c.status != "connected")
            .cloned()
            .collect(),
        _ => Vec::new(),
    };

    let has_any_holdings = !pos_rows.is_empty();
    let import_visible = *show_import.read() || !has_any_holdings;

    let net_worth_total = snap_opt
        .as_ref()
        .map_or_else(|| "0.00".to_owned(), |s| fmt_dollar_str(&s.net_worth.total));
    let mut show_nw_breakdown = use_signal(|| false);
    let unpaid_committed_opt = snap_opt.as_ref().and_then(|s| {
        Decimal::from_str(s.net_worth.liabilities.trim())
            .ok()
            .filter(|d| *d > Decimal::ZERO)
            .map(fmt_decimal_2dp)
    });
    let fmt_opt_money = |opt: Option<&str>| {
        opt.and_then(|v| Decimal::from_str(v.trim()).ok())
            .filter(|d| *d > Decimal::ZERO)
            .map(fmt_decimal_2dp)
    };
    let nw_unpaid_opt = snap_opt
        .as_ref()
        .and_then(|s| fmt_opt_money(s.net_worth.unpaid_committed.as_deref()));
    let nw_held_opt = snap_opt
        .as_ref()
        .and_then(|s| fmt_opt_money(s.net_worth.held_owed.as_deref()));
    let nw_untriaged_opt = snap_opt
        .as_ref()
        .and_then(|s| fmt_opt_money(s.net_worth.untriaged_inflows.as_deref()));
    let invested_total = snap_opt.as_ref().map_or_else(
        || "0.00".to_owned(),
        |s| fmt_dollar_str(&s.net_worth.total_positions),
    );

    let cur_view = *active_view.read();

    rsx! {
        NavBar { on_signout }
        main { class: "page-content portfolio-review",
            WindowControls {}
            DataSourceToggle {
                surface: DataSourceSurface::Portfolio,
                modes: current_modes,
                on_changed: move |_| {
                    data_modes.restart();
                    let mut ps = payroll_settings;
                    ps.restart();
                    positions.restart();
                    balances.restart();
                    connections.restart();
                },
            }
            div { class: "portfolio-header-row",
                div { class: "portfolio-title-group",
                    h1 { class: "page-title", "Portfolio Insights" }
                    if *live_paused.read() {
                        span {
                            class: "badge-mini badge-mini--est",
                            title: "Live updates paused — click Resume Live to fetch current prices",
                            "⏸ Paused"
                        }
                    } else if *live_stream_active.read() {
                        span {
                            class: "live-pill",
                            title: "Connected to server-side Finnhub WebSocket (live 1s updates during US market hours 9:30a–4:00p ET)",
                            "● Live"
                        }
                    }
                }
                div { class: "portfolio-header-actions",
                    button {
                        r#type: "button",
                        class: if *live_paused.read() { "btn btn--primary" } else { "btn btn--ghost" },
                        onclick: move |_| {
                            let next_paused = !*live_paused.peek();
                            live_paused.set(next_paused);
                            if !next_paused && !*live_refresh_in_flight.peek() {
                                live_refresh_in_flight.set(true);
                                spawn(async move {
                                    if let Ok(fresh) = portfolio_snapshot().await
                                        && !*live_paused.peek()
                                    {
                                        cached_snapshot.set(Some(fresh));
                                    }
                                    live_refresh_in_flight.set(false);
                                });
                            }
                        },
                        if *live_paused.read() { "Resume Live" } else { "Pause Live" }
                    }
                    button {
                        r#type: "button",
                        class: "btn btn--ghost",
                        title: "Refresh live quotes immediately",
                        onclick: move |_| {
                            connections.restart();
                            if !*live_refresh_in_flight.peek() {
                                live_refresh_in_flight.set(true);
                                spawn(async move {
                                    if let Ok(fresh) = portfolio_snapshot().await {
                                        cached_snapshot.set(Some(fresh));
                                    }
                                    live_refresh_in_flight.set(false);
                                });
                            }
                        },
                        "Refresh Prices"
                    }
                    if portfolio_plaid && matches!(&*plaid_status.read(), Some(Ok(s)) if s.configured) {
                        button {
                            r#type: "button",
                            class: "btn btn--ghost",
                            disabled: *plaid_syncing.read(),
                            title: "Sync brokerage holdings & cash balances from pre-stored Key Vault Plaid tokens",
                            onclick: move |_| {
                                if *plaid_syncing.peek() {
                                    return;
                                }
                                plaid_syncing.set(true);
                                spawn(async move {
                                    match sync_plaid_vault_accounts().await {
                                        Ok(r) => {
                                            positions.restart();
                                            balances.restart();
                                            connections.restart();
                                            // The sync marks the accounts it manages
                                            // (`api_managed`); reload so Configurations
                                            // shows "Via Plaid" without a page reload.
                                            let mut ps = payroll_settings;
                                            ps.restart();
                                            if let Ok(fresh) = portfolio_snapshot().await {
                                                cached_snapshot.set(Some(fresh));
                                            }
                                            if r.login_required_institutions.is_empty() {
                                                let mut notice = format!(
                                                    "Plaid synced {} item(s): {} holding(s), {} cash balance(s).",
                                                    r.items_processed,
                                                    r.positions_upserted,
                                                    r.cash_balances_updated
                                                );
                                                if !r.freshness.is_empty() {
                                                    notice.push(' ');
                                                    notice.push_str(&r.freshness.join(". "));
                                                    notice.push('.');
                                                }
                                                reauth_notice.set(Some(notice));
                                            } else {
                                                reauth_notice.set(Some(format!(
                                                    "Re-auth needed (Update Mode, 0 extra Items): {}. See docs/PLAID_TOKEN_RUNBOOK.md.",
                                                    r.login_required_institutions.join(", ")
                                                )));
                                            }
                                        }
                                        Err(e) => {
                                            reauth_notice.set(Some(format!("Plaid sync error: {e}")));
                                        }
                                    }
                                    plaid_syncing.set(false);
                                });
                            },
                            if *plaid_syncing.read() { "Syncing Plaid…" } else { "Sync Plaid" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: if import_visible { "btn btn--primary" } else { "btn btn--ghost" },
                        onclick: move |_| {
                            let next = !*show_import.read();
                            show_import.set(next);
                        },
                        if import_visible { "Hide Import" } else { "Import CSV / Paste" }
                    }
                    button {
                        r#type: "button",
                        class: if *show_ai_review.read() { "btn btn--primary" } else { "btn btn--ghost" },
                        onclick: move |_| {
                            let next = !*show_ai_review.read();
                            show_ai_review.set(next);
                        },
                        if *show_ai_review.read() { "Hide AI Review" } else { "AI Review" }
                    }
                }
            }

            // Visible brokerage API authorization alerts with 1-click Re-authorize.
            if !attention_conns.is_empty() {
                section { class: "reauth-banner", role: "alert",
                    for conn in &attention_conns {
                        {
                            let inst = conn.institution_name.clone();
                            let err_msg = conn.last_error.clone().unwrap_or_else(|| {
                                "Authorization expired — re-sign in so live holdings stay current."
                                    .to_owned()
                            });
                            rsx! {
                                div { key: "reauth-{conn.institution_name}", class: "reauth-banner__row",
                                    div { class: "reauth-banner__text",
                                        strong { "{conn.institution_name} needs re-authorization: " }
                                        span { "{err_msg}" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "btn btn--primary btn--sm",
                                        onclick: move |_| {
                                            let inst_name = inst.clone();
                                            spawn(async move {
                                                match start_brokerage_reauth(inst_name).await {
                                                    Ok(res) => {
                                                        if let Some(url) = res.auth_url {
                                                            let safe_url = serde_json::to_string(&url).unwrap_or_default();
                                                            let _ = dioxus::document::eval(&format!(
                                                                "window.open({safe_url}, '_blank', 'noopener,noreferrer');"
                                                            ))
                                                            .await;
                                                        }
                                                        reauth_notice.set(Some(res.message));
                                                    }
                                                    Err(e) => reauth_notice.set(Some(format!("Re-auth failed: {e}"))),
                                                }
                                            });
                                        },
                                        "Re-authorize"
                                    }
                                }
                            }
                        }
                    }
                    if let Some(note) = reauth_notice.read().clone() {
                        p { class: "reauth-banner__note", "{note}" }
                    }
                }
            }

            // Compact Net Worth, Invested Holdings & 3-line Cash summary strip.
            section { class: "portfolio-kpi-strip",
                div { class: "portfolio-kpi",
                    span { class: "portfolio-kpi__label", "Net Worth" }
                    strong { class: "portfolio-kpi__value", "${net_worth_total}" }
                    if let Some(unpaid) = unpaid_committed_opt {
                        {
                            let mut tip_parts = Vec::new();
                            if let Some(ref u) = nw_unpaid_opt {
                                tip_parts.push(format!("Unpaid committed: -${u}"));
                            }
                            if let Some(ref h) = nw_held_opt {
                                tip_parts.push(format!("Held for others: -${h}"));
                            }
                            if let Some(ref t) = nw_untriaged_opt {
                                tip_parts.push(format!("Untriaged inflows: -${t}"));
                            }
                            let tip_text = if tip_parts.is_empty() {
                                format!("Deductions: -${unpaid}")
                            } else {
                                tip_parts.join(" · ")
                            };
                            let breakdown_open = show_nw_breakdown();
                            rsx! {
                                div { class: "nw-deductions-row",
                                    span { class: "portfolio-kpi__sub amount--negative",
                                        "Less deductions: -${unpaid}"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "nw-help-btn",
                                        title: "{tip_text}",
                                        aria_label: "Show Net Worth deductions breakdown",
                                        aria_expanded: "{breakdown_open}",
                                        onclick: move |_| show_nw_breakdown.set(!breakdown_open),
                                        "?"
                                    }
                                    if breakdown_open {
                                        div { class: "nw-help-popover", role: "status",
                                            if let Some(u) = nw_unpaid_opt {
                                                div { "Unpaid committed: -${u}" }
                                            }
                                            if let Some(h) = nw_held_opt {
                                                div { "Held for others: -${h}" }
                                            }
                                            if let Some(t) = nw_untriaged_opt {
                                                div { "Untriaged inflows: -${t}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "portfolio-kpi",
                    span { class: "portfolio-kpi__label", "Invested Holdings" }
                    strong { class: "portfolio-kpi__value", "${invested_total}" }
                }
                div { class: "portfolio-kpi portfolio-kpi--cash",
                    span { class: "portfolio-kpi__label", "Cash" }
                    div { class: "cash-breakdown-list",
                        div { class: "cash-breakdown-row cash-breakdown-row--total",
                            span { "Total Cash" }
                            strong { class: "amount", "${fmt_dollar_str(&cash_summary.total_cash)}" }
                        }
                        div { class: "cash-breakdown-row",
                            span { "Personal (Checking / Savings)" }
                            span { class: "amount", "${fmt_dollar_str(&cash_summary.personal_cash)}" }
                        }
                        div { class: "cash-breakdown-row",
                            span { "Investment Accounts" }
                            span { class: "amount", "${fmt_dollar_str(&cash_summary.investment_cash)}" }
                        }
                    }
                }
            }

            // Money held for others / owed back (§2.11); nothing while there is none.
            HeldMoney {}

            if import_visible {
                section { class: "portfolio-card portfolio-upload",
                    h2 { "Import & Update Holdings" }
                    PortfolioIntakePanel { positions, balances, snapshot }
                }
            }

            if *show_ai_review.read() {
                section { class: "portfolio-card portfolio-ai-review",
                    ReviewPanel { models: models.read().clone() }
                    super::model_tiers_panel::ModelTiersPanel {
                        on_changed: move |()| models.restart(),
                    }
                }
            }

            // Agentic Portfolio Assistant (Propose -> Confirm, mirrors /budget).
            PortfolioAssistantBar {
                positions,
                balances,
                snapshot,
                payroll_settings,
            }

            // Single unified table for the entire /portfolio page with 3 view-switcher buttons.
            section { class: "portfolio-card portfolio-main-table-card",
                div { class: "portfolio-view-toolbar",
                    div { class: "portfolio-view-switcher", role: "tablist",
                        button {
                            r#type: "button",
                            role: "tab",
                            aria_selected: cur_view == PortfolioTableView::Aggregate,
                            class: if cur_view == PortfolioTableView::Aggregate { "btn btn--primary" } else { "btn btn--ghost" },
                            onclick: move |_| active_view.set(PortfolioTableView::Aggregate),
                            "Aggregate Account Summary"
                        }
                        button {
                            r#type: "button",
                            role: "tab",
                            aria_selected: cur_view == PortfolioTableView::Holdings,
                            class: if cur_view == PortfolioTableView::Holdings { "btn btn--primary" } else { "btn btn--ghost" },
                            onclick: move |_| active_view.set(PortfolioTableView::Holdings),
                            "Holdings"
                        }
                        button {
                            r#type: "button",
                            role: "tab",
                            aria_selected: cur_view == PortfolioTableView::Configurations,
                            class: if cur_view == PortfolioTableView::Configurations { "btn btn--primary" } else { "btn btn--ghost" },
                            onclick: move |_| active_view.set(PortfolioTableView::Configurations),
                            "Configurations"
                        }
                    }
                    KeyColumnsToggle {}
                }

                match cur_view {
                    PortfolioTableView::Aggregate => rsx! {
                        if let Some(snap) = snap_opt.clone() {
                            AggregateAccountTable {
                                summaries: snap.account_summaries,
                                on_select_account: move |()| active_view.set(PortfolioTableView::Holdings),
                            }
                        } else {
                            match &*snapshot.read() {
                                None => rsx! { p { class: "loading-text", "Loading account summary…" } },
                                Some(Err(_)) => rsx! { p { class: "error-text", "Could not load portfolio snapshot." } },
                                Some(Ok(snap)) => rsx! {
                                    AggregateAccountTable {
                                        summaries: snap.account_summaries.clone(),
                                        on_select_account: move |()| active_view.set(PortfolioTableView::Holdings),
                                    }
                                },
                            }
                        }
                    },
                    PortfolioTableView::Holdings => rsx! {
                        if let Some(snap) = snap_opt.clone() {
                            HoldingsDetailTable {
                                rows: snap.positions,
                                cash: cash_rows.clone(),
                            }
                        } else {
                            match &*snapshot.read() {
                                None => rsx! { p { class: "loading-text", "Loading holdings…" } },
                                Some(Err(_)) => rsx! { p { class: "error-text", "Could not load holdings snapshot." } },
                                Some(Ok(snap)) => rsx! {
                                    HoldingsDetailTable {
                                        rows: snap.positions.clone(),
                                        cash: cash_rows.clone(),
                                    }
                                },
                            }
                        }
                    },
                    PortfolioTableView::Configurations => rsx! {
                        AccountConfigurationsTable {
                            rows: pos_rows.clone(),
                            settings: settings_rows.clone(),
                            positions,
                            snapshot,
                            payroll_settings,
                        }
                    },
                }
            }
        }
    }
}

/// Natural-language agentic Portfolio Assistant bar (Propose -> Confirm).
///
/// Mirrors the `/budget` assistant: lets the user rename accounts, adjust cash
/// balances / reserved flags, remove stale duplicates, update holdings, or edit
/// 401(k)/DRIP configs in plain English — asking clarifying questions whenever
/// something is missing or ambiguous, and always confirming before mutating DB.
#[component]
fn PortfolioAssistantBar(
    positions: Resource<Result<Vec<PositionDto>, ServerFnError>>,
    balances: Resource<Result<Vec<CashBalanceDto>, ServerFnError>>,
    snapshot: Resource<Result<PortfolioSnapshotDto, ServerFnError>>,
    payroll_settings: Resource<Result<Vec<PayrollContributionSettingDto>, ServerFnError>>,
) -> Element {
    let mut prompt = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut proposal = use_signal(|| None::<PortfolioAssistantProposalDto>);
    let mut feedback = use_signal(|| None::<Result<String, String>>);

    let on_ask = move |_| {
        if *busy.read() {
            return;
        }
        let text = prompt.read().clone();
        if text.trim().is_empty() {
            return;
        }
        busy.set(true);
        feedback.set(None);
        proposal.set(None);
        spawn(async move {
            match propose_portfolio_action(text).await {
                Ok(prop) => proposal.set(Some(prop)),
                Err(e) => feedback.set(Some(Err(format!("{e}")))),
            }
            busy.set(false);
        });
    };

    let on_confirm = move |_| {
        if *busy.read() {
            return;
        }
        let Some(prop) = proposal.read().clone() else {
            return;
        };
        busy.set(true);
        feedback.set(None);
        let mut pos_res = positions;
        let mut bal_res = balances;
        let mut snap_res = snapshot;
        let mut ps_res = payroll_settings;
        spawn(async move {
            match confirm_portfolio_action(prop.actions).await {
                Ok(res) => {
                    proposal.set(None);
                    prompt.set(String::new());
                    feedback.set(Some(Ok(res.message)));
                    pos_res.restart();
                    bal_res.restart();
                    snap_res.restart();
                    ps_res.restart();
                }
                Err(e) => feedback.set(Some(Err(format!("{e}")))),
            }
            busy.set(false);
        });
    };

    let prop_opt = proposal.read().clone();
    let has_mutations = prop_opt.as_ref().is_some_and(|p| {
        p.actions.iter().any(|a| {
            !matches!(
                a,
                PortfolioActionDto::AskClarification { .. }
                    | PortfolioActionDto::AnswerQuestion { .. }
            )
        })
    });

    rsx! {
        section { class: "portfolio-card assistant-card",
            div { class: "assistant-input-row",
                textarea {
                    class: "assistant-textarea",
                    rows: "2",
                    placeholder: "Ask Portfolio Assistant — e.g. \"Rename Chase to Bank of America ••••9428\" or \"Mark Bank of America ••••7009 as Reserved\"",
                    value: "{prompt}",
                    disabled: *busy.read(),
                    oninput: move |e| prompt.set(e.value()),
                }
                button {
                    r#type: "button",
                    class: "btn btn--primary",
                    disabled: *busy.read() || prompt.read().trim().is_empty(),
                    onclick: on_ask,
                    if *busy.read() { "Thinking…" } else { "Ask Assistant" }
                }
            }

            if let Some(prop) = prop_opt {
                div { class: "assistant-proposal",
                    p { class: "assistant-proposal__summary",
                        strong { "{prop.summary}" }
                        span { class: "muted-text", " ({prop.model_used})" }
                    }
                    ul { class: "assistant-proposal__list",
                        for (idx, act) in prop.actions.iter().enumerate() {
                            li { key: "pa-{idx}", {describe_portfolio_action(act)} }
                        }
                    }
                    div { class: "assistant-proposal__actions",
                        if has_mutations {
                            button {
                                r#type: "button",
                                class: "btn btn--primary btn--sm",
                                disabled: *busy.read(),
                                onclick: on_confirm,
                                if *busy.read() { "Applying…" } else { "Confirm & Apply" }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "btn btn--ghost btn--sm",
                            disabled: *busy.read(),
                            onclick: move |_| proposal.set(None),
                            if has_mutations { "Cancel" } else { "Dismiss" }
                        }
                    }
                }
            }

            match feedback.read().clone() {
                Some(Ok(msg)) => rsx! { p { class: "status-text", "{msg}" } },
                Some(Err(err)) => rsx! { p { class: "error-text", role: "alert", "{err}" } },
                None => rsx! {},
            }
        }
    }
}

#[must_use]
fn describe_portfolio_action(action: &PortfolioActionDto) -> String {
    match action {
        PortfolioActionDto::RenameAccount {
            old_label,
            new_label,
        } => format!("Rename account '{old_label}' → '{new_label}'"),
        PortfolioActionDto::UpsertCashBalance {
            account_label,
            balance,
            reserved,
        } => format!(
            "Set cash balance for '{account_label}' to {balance}{}",
            if *reserved { " (Reserved)" } else { "" }
        ),
        PortfolioActionDto::DeleteCashBalance { account_label } => {
            format!("Remove cash account '{account_label}'")
        }
        PortfolioActionDto::DeleteAccountPositions { account_label } => {
            format!("Remove all holdings for account '{account_label}'")
        }
        PortfolioActionDto::UpsertHolding {
            account_label,
            ticker,
            shares,
            cost_basis,
            drip_enabled,
        } => format!(
            "Upsert {ticker} in '{account_label}': {shares} sh{}{}",
            cost_basis
                .map(|c| format!(", cost basis {c}"))
                .unwrap_or_default(),
            drip_enabled
                .map(|d| format!(", DRIP {}", if d { "on" } else { "off" }))
                .unwrap_or_default()
        ),
        PortfolioActionDto::DeleteHolding {
            account_label,
            ticker,
        } => format!("Delete holding {ticker} from '{account_label}'"),
        PortfolioActionDto::UpdateAccountConfig {
            account_label,
            api_managed,
            drip_enabled,
            auto_payroll_enabled,
            per_paycheck_amount,
        } => {
            let mut parts = Vec::new();
            if let Some(api) = api_managed {
                parts.push(if *api {
                    "Source: Via API".to_owned()
                } else {
                    "Source: Local CSV / Estimation".to_owned()
                });
            }
            if let Some(d) = drip_enabled {
                parts.push(format!("Account DRIP: {}", if *d { "on" } else { "off" }));
            }
            if let Some(ap) = auto_payroll_enabled {
                parts.push(format!("Auto 401(k): {}", if *ap { "on" } else { "off" }));
            }
            if let Some(amt) = per_paycheck_amount {
                parts.push(format!("Per paycheck: {amt}"));
            }
            format!("Update config for '{account_label}': {}", parts.join(", "))
        }
        PortfolioActionDto::AskClarification { question } => format!("Question: {question}"),
        PortfolioActionDto::AnswerQuestion { answer } => answer.clone(),
    }
}

/// Format a raw decimal string to 2 decimal places with comma grouping (e.g. `12345.6` -> `12,345.60`).
#[must_use]
fn fmt_dollar_str(raw: &str) -> String {
    let Ok(dec) = Decimal::from_str(raw.trim()) else {
        return raw.to_owned();
    };
    fmt_decimal_2dp(dec)
}

#[must_use]
fn fmt_decimal_2dp(dec: Decimal) -> String {
    let neg = dec.is_sign_negative();
    let abs_str = format!("{:.2}", dec.abs());
    let (int_part, frac_part) = abs_str.split_once('.').unwrap_or((&abs_str, "00"));
    let mut grouped = String::with_capacity(int_part.len() + int_part.len() / 3);
    for (idx, ch) in int_part.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let int_grouped: String = grouped.chars().rev().collect();
    if neg {
        format!("-{int_grouped}.{frac_part}")
    } else {
        format!("{int_grouped}.{frac_part}")
    }
}

/// Format a signed dollar + optional percent string and return `(text, css_class)`.
#[must_use]
fn fmt_signed_change(dollars: Option<&str>, pct: Option<&str>) -> (String, &'static str) {
    let Some(raw_d) = dollars else {
        return ("—".to_owned(), "");
    };
    let Ok(dec) = Decimal::from_str(raw_d.trim()) else {
        return ("—".to_owned(), "");
    };
    let sign = if dec > Decimal::ZERO { "+" } else { "" };
    let cls = match dec.cmp(&Decimal::ZERO) {
        std::cmp::Ordering::Greater => "amount amount--positive",
        std::cmp::Ordering::Less => "amount amount--negative",
        std::cmp::Ordering::Equal => "amount",
    };
    let formatted_d = if dec < Decimal::ZERO {
        format!("-${}", fmt_decimal_2dp(dec.abs()))
    } else {
        format!("{sign}${}", fmt_decimal_2dp(dec))
    };
    let text = match pct {
        Some(p) => {
            let p_dec = Decimal::from_str(p.trim()).unwrap_or(Decimal::ZERO);
            let p_sign = if p_dec > Decimal::ZERO { "+" } else { "" };
            format!("{formatted_d} ({p_sign}{p}%)")
        }
        None => formatted_d,
    };
    (text, cls)
}

/// Format an RFC3339 timestamp as a compact `MM/DD HH:MM` UTC label for the
/// Morgan Stanley-style `Last ($) / As Of` column.
#[must_use]
fn fmt_short_as_of(rfc3339: Option<&str>) -> String {
    let Some(raw) = rfc3339 else {
        return String::new();
    };
    // `2026-12-07T19:45:00Z` -> `12/07 19:45`
    if raw.len() >= 16 {
        format!("{}/{} {}", &raw[5..7], &raw[8..10], &raw[11..16])
    } else {
        raw.to_owned()
    }
}

/// View 1: Aggregate Account Summary (1 row per account + Portfolio Total footer;
/// Quantity intentionally omitted).
#[component]
fn AggregateAccountTable(
    summaries: Vec<AccountSummaryRowDto>,
    on_select_account: EventHandler<()>,
) -> Element {
    if summaries.is_empty() {
        return rsx! {
            p { class: "empty-text",
                "No accounts yet. Upload one or more brokerage CSVs above to populate your portfolio."
            }
        };
    }

    // Compute Portfolio Total footer using exact Decimal math (`BUDGET-MONEY-1`).
    let mut tot_mv = Decimal::ZERO;
    let mut tot_unavail = Decimal::ZERO;
    let mut tot_today = Decimal::ZERO;
    let mut has_today = false;
    let mut tot_cost = Decimal::ZERO;
    let mut has_cost = false;
    let mut tot_gain = Decimal::ZERO;
    let mut has_gain = false;
    let mut tot_div = Decimal::ZERO;
    let mut has_div = false;

    for s in &summaries {
        if let Ok(mv) = Decimal::from_str(s.market_value.trim()) {
            tot_mv += mv;
        }
        if let Some(u) = s
            .unavailable_cash
            .as_deref()
            .and_then(|v| Decimal::from_str(v.trim()).ok())
        {
            tot_unavail += u;
        }
        if let Some(d) = s
            .today_change
            .as_deref()
            .and_then(|v| Decimal::from_str(v).ok())
        {
            tot_today += d;
            has_today = true;
        }
        if let Some(c) = s
            .adjusted_cost
            .as_deref()
            .and_then(|v| Decimal::from_str(v).ok())
        {
            tot_cost += c;
            has_cost = true;
        }
        if let Some(g) = s
            .unrealized_gain_loss
            .as_deref()
            .and_then(|v| Decimal::from_str(v).ok())
        {
            tot_gain += g;
            has_gain = true;
        }
        if let Some(dv) = s
            .est_annual_div
            .as_deref()
            .and_then(|v| Decimal::from_str(v).ok())
        {
            tot_div += dv;
            has_div = true;
        }
    }

    let tot_today_str = has_today.then(|| tot_today.round_dp(2).to_string());
    let tot_today_pct = if has_today && (tot_mv - tot_today) > Decimal::ZERO {
        Some(
            ((tot_today / (tot_mv - tot_today)) * Decimal::from(100))
                .round_dp(2)
                .to_string(),
        )
    } else {
        None
    };
    let (tot_today_txt, tot_today_cls) =
        fmt_signed_change(tot_today_str.as_deref(), tot_today_pct.as_deref());

    let tot_gain_str = has_gain.then(|| tot_gain.round_dp(2).to_string());
    let tot_gain_pct = if has_gain && tot_cost > Decimal::ZERO {
        Some(
            ((tot_gain / tot_cost) * Decimal::from(100))
                .round_dp(2)
                .to_string(),
        )
    } else {
        None
    };
    let (tot_gain_txt, tot_gain_cls) =
        fmt_signed_change(tot_gain_str.as_deref(), tot_gain_pct.as_deref());

    let tot_yield = if has_div && tot_mv > Decimal::ZERO {
        format!("{}%", ((tot_div / tot_mv) * Decimal::from(100)).round_dp(2))
    } else {
        "—".to_owned()
    };

    rsx! {
        div { class: "portfolio-table-wrap",
            table { class: "positions-table portfolio-unified-table",
                thead {
                    tr {
                        th { "Account" }
                        th { class: "num", "Market Value" }
                        th { class: "num", "Today's Change" }
                        th { class: "num", "Unrealized Gain/Loss" }
                        th { class: "num col-opt", "Adjusted Cost" }
                        th { class: "num col-opt", "Est. Annual Div" }
                        th { class: "num col-opt", "Current Yield" }
                    }
                }
                tbody {
                    for s in &summaries {
                        {
                            let (today_txt, today_cls) = fmt_signed_change(
                                s.today_change.as_deref(),
                                s.today_change_pct.as_deref(),
                            );
                            let (gain_txt, gain_cls) = fmt_signed_change(
                                s.unrealized_gain_loss.as_deref(),
                                s.unrealized_gain_loss_pct.as_deref(),
                            );
                            let mv_txt = format!("${}", fmt_dollar_str(&s.market_value));
                            let cost_txt = s
                                .adjusted_cost
                                .as_deref()
                                .map_or_else(|| "—".to_owned(), |c| format!("${}", fmt_dollar_str(c)));
                            let div_txt = s
                                .est_annual_div
                                .as_deref()
                                .map_or_else(|| "—".to_owned(), |d| format!("${}", fmt_dollar_str(d)));
                            let yield_txt = s
                                .current_yield_pct
                                .as_deref()
                                .map_or_else(|| "—".to_owned(), |y| format!("{y}%"));
                            let sub = if s.holding_count > 0 {
                                format!(
                                    "{} holding{}",
                                    s.holding_count,
                                    if s.holding_count == 1 { "" } else { "s" }
                                )
                            } else {
                                s.account_type.clone()
                            };
                            rsx! {
                                tr {
                                    key: "{s.account_label}",
                                    class: "portfolio-summary-row",
                                    onclick: move |_| on_select_account.call(()),
                                    td {
                                        div { class: "account-cell-title", "{s.account_label}" }
                                        div { class: "account-cell-sub", "{sub}" }
                                    }
                                    td { class: "amount",
                                        "{mv_txt}"
                                        if s.has_estimates {
                                            span {
                                                class: "badge-mini badge-mini--est",
                                                title: "{s.estimate_reason.clone().unwrap_or_else(|| \"Estimated value\".to_owned())}",
                                                "(Est.)"
                                            }
                                        }
                                        if let Some(unavail) = s.unavailable_cash.as_deref() {
                                            div {
                                                class: "account-cell-sub",
                                                title: "{s.unavailable_reason.clone().unwrap_or_else(|| \"Pending, untriaged, or held cash\".to_owned())}",
                                                "(${fmt_dollar_str(unavail)} unavailable)"
                                            }
                                        }
                                    }
                                    td { class: "{today_cls}", "{today_txt}" }
                                    td { class: "{gain_cls}", "{gain_txt}" }
                                    td { class: "amount col-opt", "{cost_txt}" }
                                    td { class: "amount col-opt", "{div_txt}" }
                                    td { class: "amount col-opt", "{yield_txt}" }
                                }
                            }
                        }
                    }
                }
                tfoot {
                    tr { class: "portfolio-total-row",
                        td { strong { "Portfolio Total" } }
                        td { class: "amount",
                            strong { "${fmt_decimal_2dp(tot_mv)}" }
                            if summaries.iter().any(|s| s.has_estimates) {
                                span {
                                    class: "badge-mini badge-mini--est",
                                    title: "Includes one or more accounts with S&P 500 proxy or DRIP/payroll estimates",
                                    "(Est.)"
                                }
                            }
                            if tot_unavail > Decimal::ZERO {
                                div {
                                    class: "account-cell-sub",
                                    title: "Total cash currently inaccessible across cash accounts (pending outflows, untriaged inflows, or held money)",
                                    "(${fmt_decimal_2dp(tot_unavail)} unavailable)"
                                }
                            }
                        }
                        td { class: "{tot_today_cls}", strong { "{tot_today_txt}" } }
                        td { class: "{tot_gain_cls}", strong { "{tot_gain_txt}" } }
                        td { class: "amount col-opt",
                            strong {
                                {if has_cost { format!("${}", fmt_decimal_2dp(tot_cost)) } else { "—".to_owned() }}
                            }
                        }
                        td { class: "amount col-opt",
                            strong {
                                {if has_div { format!("${}", fmt_decimal_2dp(tot_div)) } else { "—".to_owned() }}
                            }
                        }
                        td { class: "amount col-opt", strong { "{tot_yield}" } }
                    }
                }
            }
        }
    }
}

/// View 2: Holdings (Per Account) — Morgan Stanley-style columns grouped under
/// collapsible account header rows inside ONE table.
///
/// Each account header shows the account's full value, holdings plus the cash
/// balance recorded under the same label, so it matches the Aggregate view and the
/// brokerage's own account value; the cash part is spelled out beside it.
#[component]
fn HoldingsDetailTable(rows: Vec<PricedPositionDto>, cash: Vec<CashBalanceDto>) -> Element {
    let mut collapsed = use_signal(BTreeSet::<String>::new);

    if rows.is_empty() {
        return rsx! {
            p { class: "empty-text",
                "No holdings entered yet. Upload brokerage CSVs above to get started."
            }
        };
    }

    // Group holdings by account preserving first-seen order.
    let mut groups: Vec<(String, Vec<PricedPositionDto>)> = Vec::new();
    for r in rows {
        if let Some((_, list)) = groups.iter_mut().find(|(a, _)| a == &r.account_label) {
            list.push(r);
        } else {
            groups.push((r.account_label.clone(), vec![r]));
        }
    }

    rsx! {
        div { class: "portfolio-table-wrap",
            table { class: "positions-table portfolio-unified-table",
                thead {
                    tr {
                        th { "Symbol" }
                        th { class: "num", "Market Value" }
                        th { class: "num", "Today's Change" }
                        th { class: "num col-opt", "Last ($) / As Of" }
                        th { class: "num col-opt", "Quantity" }
                        th { class: "num", "Unrealized Gain/Loss" }
                        th { class: "num col-opt", "Adjusted Cost" }
                        th { class: "num col-opt", "Div. / Share ($)" }
                        th { class: "num col-opt", "Current Yield" }
                    }
                }
                tbody {
                    for (account, acct_rows) in groups {
                        {
                            let is_collapsed = collapsed.read().contains(&account);
                            let acct_toggle = account.clone();
                            let acct_mv: Decimal = acct_rows
                                .iter()
                                .filter_map(|p| p.market_value.as_deref())
                                .filter_map(|s| Decimal::from_str(s).ok())
                                .sum();
                            let acct_cash = account_cash(&cash, &account);
                            let acct_total = acct_mv + acct_cash;
                            let chevron = if is_collapsed { "▸" } else { "▾" };
                            let count = acct_rows.len();
                            rsx! {
                                tr {
                                    key: "hdr-{account}",
                                    class: "portfolio-account-group-row",
                                    onclick: move |_| {
                                        let mut set = collapsed.read().clone();
                                        if set.contains(&acct_toggle) {
                                            set.remove(&acct_toggle);
                                        } else {
                                            set.insert(acct_toggle.clone());
                                        }
                                        collapsed.set(set);
                                    },
                                    td { colspan: "9",
                                        div { class: "portfolio-account-group-row__inner",
                                            span { class: "portfolio-account-group-row__title",
                                                "{chevron} {account} "
                                                span { class: "muted-text", "({count})" }
                                            }
                                            span { class: "portfolio-account-group-row__mv amount",
                                                "${fmt_decimal_2dp(acct_total)}"
                                                if acct_cash != Decimal::ZERO {
                                                    span { class: "muted-text",
                                                        " (incl. ${fmt_decimal_2dp(acct_cash)} cash)"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if !is_collapsed {
                                    for p in acct_rows {
                                        {
                                            let mv_txt = p
                                                .market_value
                                                .as_deref()
                                                .map_or_else(|| "—".to_owned(), |m| format!("${}", fmt_dollar_str(m)));
                                            let (today_txt, today_cls) = fmt_signed_change(
                                                p.daily_change.as_deref(),
                                                p.daily_change_pct.as_deref(),
                                            );
                                            let last_price = p
                                                .price
                                                .as_deref()
                                                .map_or_else(|| "—".to_owned(), |pr| format!("${}", fmt_dollar_str(pr)));
                                            let as_of_short = fmt_short_as_of(p.as_of.as_deref());
                                            let (gain_txt, gain_cls) = fmt_signed_change(
                                                p.unrealized_gain_loss.as_deref(),
                                                p.unrealized_gain_loss_pct.as_deref(),
                                            );
                                            let cost_txt = p
                                                .cost_basis
                                                .as_deref()
                                                .map_or_else(|| "—".to_owned(), |c| format!("${}", fmt_dollar_str(c)));
                                            let div_txt = p
                                                .annual_div_per_share
                                                .as_deref()
                                                .map_or_else(|| "—".to_owned(), |d| format!("${d}"));
                                            let yield_txt = p
                                                .current_yield_pct
                                                .as_deref()
                                                .map_or_else(|| "—".to_owned(), |y| format!("{y}%"));
                                            let row_cls = if p.is_stale { "holding-row--stale" } else { "" };
                                            rsx! {
                                                tr { key: "{account}-{p.ticker}", class: "{row_cls}",
                                                    td {
                                                        strong { "{p.ticker}" }
                                                        if p.drip_enabled {
                                                            span { class: "badge-mini", " DRIP" }
                                                        }
                                                    }
                                                    td { class: "amount",
                                                        "{mv_txt}"
                                                        if p.shares_estimated
                                                            || matches!(
                                                                p.provenance.as_deref(),
                                                                Some("market:sp500_proxy" | "manual")
                                                            )
                                                        {
                                                            span {
                                                                class: "badge-mini badge-mini--est",
                                                                title: "Estimated value (S&P 500 proxy or DRIP/payroll estimate)",
                                                                "(Est.)"
                                                            }
                                                        }
                                                    }
                                                    td { class: "{today_cls}", "{today_txt}" }
                                                    td { class: "amount col-opt",
                                                        div { "{last_price}" }
                                                        if p.provenance.as_deref() == Some("market:sp500_proxy") {
                                                            span { class: "badge-mini badge-mini--est", title: "Estimated from CSV value scaled by S&P 500 (SPY) swings since upload", "S&P 500 proxy" }
                                                        } else if p.provenance.as_deref() == Some("manual") {
                                                            span { class: "badge-mini badge-mini--est", title: "Baseline value from uploaded CSV", "CSV value" }
                                                        } else if !as_of_short.is_empty() {
                                                            div { class: "cell-sub", "{as_of_short}" }
                                                        }
                                                    }
                                                    td { class: "amount col-opt",
                                                        div { "{p.shares}" }
                                                        if p.shares_estimated {
                                                            span { class: "badge-mini badge-mini--est", title: "{p.estimated_badge.clone().unwrap_or_default()}", "Est." }
                                                        }
                                                    }
                                                    td { class: "{gain_cls}", "{gain_txt}" }
                                                    td { class: "amount col-opt", "{cost_txt}" }
                                                    td { class: "amount col-opt", "{div_txt}" }
                                                    td { class: "amount col-opt", "{yield_txt}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountConfigDraft {
    account_label: String,
    holding_count: usize,
    api_managed: bool,
    drip_enabled: bool,
    auto_payroll_enabled: bool,
    per_paycheck_raw: String,
    last_synced: Option<String>,
}

/// View 3: Configurations — one row per account with its (read-only) Source
/// Mode, Account DRIP, and Auto 401(k) / Payroll settings, saved via ONE **Save
/// Configurations** button. The source mode follows the global Portfolio data
/// source switch (m0015) plus which accounts Plaid actually syncs.
#[component]
fn AccountConfigurationsTable(
    rows: Vec<PositionDto>,
    settings: Vec<PayrollContributionSettingDto>,
    positions: Resource<Result<Vec<PositionDto>, ServerFnError>>,
    snapshot: Resource<Result<PortfolioSnapshotDto, ServerFnError>>,
    payroll_settings: Resource<Result<Vec<PayrollContributionSettingDto>, ServerFnError>>,
) -> Element {
    let grouped = group_by_account(&rows);

    let build_drafts = || -> BTreeMap<String, AccountConfigDraft> {
        let mut map = BTreeMap::new();
        for (acct, acct_rows) in &grouped {
            let saved = settings.iter().find(|s| s.account_label == *acct);
            let all_drip = !acct_rows.is_empty() && acct_rows.iter().all(|p| p.drip_enabled);
            map.insert(
                acct.clone(),
                AccountConfigDraft {
                    account_label: acct.clone(),
                    holding_count: acct_rows.len(),
                    api_managed: saved.is_some_and(|s| s.api_managed),
                    drip_enabled: all_drip,
                    auto_payroll_enabled: saved
                        .is_some_and(|s| s.auto_payroll_enabled && !s.api_managed),
                    per_paycheck_raw: saved
                        .filter(|s| s.per_paycheck_amount.is_positive())
                        .map(|s| s.per_paycheck_amount.as_decimal().to_string())
                        .unwrap_or_default(),
                    last_synced: saved.and_then(|s| s.last_applied_paycheck_date.clone()),
                },
            );
        }
        map
    };

    let mut drafts = use_signal(build_drafts);
    let mut saving = use_signal(|| false);
    let mut syncing = use_signal(|| false);
    let mut feedback = use_signal(|| None::<Result<String, String>>);

    // Ensure newly uploaded accounts appear in the drafts map.
    {
        let current = drafts.read().clone();
        let mut needs_sync = false;
        for (acct, _) in &grouped {
            if !current.contains_key(acct) {
                needs_sync = true;
                break;
            }
        }
        if needs_sync {
            drafts.set(build_drafts());
        }
    }

    if grouped.is_empty() {
        return rsx! {
            p { class: "empty-text",
                "No investment accounts yet. Upload brokerage CSVs above to configure DRIP, 401(k) payroll estimation, or API mode."
            }
        };
    }

    let on_save_all = move |_| {
        if *saving.read() {
            return;
        }
        let updates: Vec<AccountConfigUpdateDto> = drafts
            .read()
            .values()
            .map(|d| AccountConfigUpdateDto {
                account_label: d.account_label.clone(),
                api_managed: d.api_managed,
                drip_enabled: d.drip_enabled,
                auto_payroll_enabled: !d.api_managed && d.auto_payroll_enabled,
                per_paycheck_amount_raw: d.per_paycheck_raw.clone(),
            })
            .collect();
        saving.set(true);
        feedback.set(None);
        let mut pos_res = positions;
        let mut snap_res = snapshot;
        let mut ps_res = payroll_settings;
        spawn(async move {
            match save_portfolio_account_configs(updates).await {
                Ok(_) => {
                    feedback.set(Some(Ok("Account configurations saved.".to_owned())));
                    pos_res.restart();
                    snap_res.restart();
                    ps_res.restart();
                }
                Err(e) => {
                    feedback.set(Some(Err(format!("Could not save configurations: {e}"))));
                }
            }
            saving.set(false);
        });
    };

    let any_payroll_enabled = drafts
        .read()
        .values()
        .any(|d| d.auto_payroll_enabled && !d.api_managed);

    let on_sync_paychecks = move |_| {
        if *syncing.read() {
            return;
        }
        syncing.set(true);
        feedback.set(None);
        let mut pos_res = positions;
        let mut snap_res = snapshot;
        let mut ps_res = payroll_settings;
        spawn(async move {
            match apply_pending_payroll_contributions().await {
                Ok(res) => {
                    if res.accounts_updated > 0 {
                        feedback.set(Some(Ok(format!(
                            "Applied {} paycheck{} across {} account{}: {}",
                            res.paychecks_applied,
                            if res.paychecks_applied == 1 { "" } else { "s" },
                            res.accounts_updated,
                            if res.accounts_updated == 1 { "" } else { "s" },
                            res.details.join("; ")
                        ))));
                        pos_res.restart();
                        snap_res.restart();
                        ps_res.restart();
                    } else if !res.details.is_empty() {
                        feedback.set(Some(Ok(res.details.join("; "))));
                    } else {
                        feedback.set(Some(Ok(
                            "All opted-in payroll accounts are already up to date.".to_owned(),
                        )));
                    }
                }
                Err(e) => feedback.set(Some(Err(format!("Payroll sync failed: {e}")))),
            }
            syncing.set(false);
        });
    };

    let draft_list: Vec<AccountConfigDraft> = drafts.read().values().cloned().collect();

    rsx! {
        div { class: "portfolio-table-wrap",
            table { class: "positions-table portfolio-unified-table",
                thead {
                    tr {
                        th { "Account" }
                        th { class: "col-opt", "Source Mode" }
                        th { "Account DRIP" }
                        th { "Auto 401(k) / Payroll" }
                        th { "Per Paycheck ($)" }
                        th { class: "col-opt", "Last Synced" }
                    }
                }
                tbody {
                    for d in draft_list {
                        {
                            let k_drip = d.account_label.clone();
                            let k_auto = d.account_label.clone();
                            let k_amt = d.account_label.clone();
                            let is_api = d.api_managed;
                            let count = d.holding_count;
                            rsx! {
                                tr { key: "cfg-{d.account_label}",
                                    td {
                                        div { class: "account-cell-title", "{d.account_label}" }
                                        div { class: "account-cell-sub",
                                            "{count} holding"
                                            {if count == 1 { "" } else { "s" }}
                                        }
                                    }
                                    td { class: "col-opt",
                                        // Read-only since m0015: the global Portfolio data
                                        // source switch (top of page) + which accounts Plaid
                                        // actually syncs decide this.
                                        if is_api {
                                            span { class: "badge-api", title: "Synced by Plaid; CSV/manual edits are skipped", "Via Plaid" }
                                        } else {
                                            span { class: "account-cell-sub", "CSV / Estimation" }
                                        }
                                    }
                                    td {
                                        label { class: "config-check-label",
                                            input {
                                                r#type: "checkbox",
                                                checked: d.drip_enabled,
                                                disabled: *saving.read(),
                                                onchange: move |evt: Event<FormData>| {
                                                    let mut map = drafts.read().clone();
                                                    if let Some(item) = map.get_mut(&k_drip) {
                                                        item.drip_enabled = evt.checked();
                                                    }
                                                    drafts.set(map);
                                                },
                                            }
                                            " DRIP"
                                        }
                                    }
                                    td {
                                        if is_api {
                                            span { class: "badge-api", "API supersedes estimates" }
                                        } else {
                                            label { class: "config-check-label",
                                                input {
                                                    r#type: "checkbox",
                                                    checked: d.auto_payroll_enabled,
                                                    disabled: *saving.read(),
                                                    onchange: move |evt: Event<FormData>| {
                                                        let mut map = drafts.read().clone();
                                                        if let Some(item) = map.get_mut(&k_auto) {
                                                            item.auto_payroll_enabled = evt.checked();
                                                        }
                                                        drafts.set(map);
                                                    },
                                                }
                                                " Auto-reinvest"
                                            }
                                            if d.auto_payroll_enabled && count != 1 {
                                                div { class: "cell-sub", "Requires 1 holding" }
                                            }
                                        }
                                    }
                                    td {
                                        input {
                                            r#type: "text",
                                            inputmode: "decimal",
                                            class: "payroll-amount-input",
                                            placeholder: "750.00",
                                            value: "{d.per_paycheck_raw}",
                                            disabled: *saving.read() || is_api || !d.auto_payroll_enabled,
                                            oninput: move |evt: Event<FormData>| {
                                                let mut map = drafts.read().clone();
                                                if let Some(item) = map.get_mut(&k_amt) {
                                                    item.per_paycheck_raw = evt.value();
                                                }
                                                drafts.set(map);
                                            },
                                        }
                                    }
                                    td { class: "muted-text col-opt",
                                        {d.last_synced.clone().unwrap_or_else(|| "—".to_owned())}
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        div { class: "config-save-bar",
            button {
                r#type: "button",
                class: "btn btn--primary",
                disabled: *saving.read(),
                onclick: on_save_all,
                if *saving.read() { "Saving…" } else { "Save Configurations" }
            }
            if any_payroll_enabled {
                button {
                    r#type: "button",
                    class: "btn btn--ghost",
                    disabled: *syncing.read() || *saving.read(),
                    onclick: on_sync_paychecks,
                    if *syncing.read() { "Syncing…" } else { "Sync Paychecks to 401(k)" }
                }
            }
            match feedback.read().clone() {
                Some(Ok(msg)) => rsx! { span { class: "status-text", "{msg}" } },
                Some(Err(err)) => rsx! { span { class: "error-text", role: "alert", "{err}" } },
                None => rsx! {},
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Phase 6: the AI review panel (model dropdown + Run Review + insight cards)
// ---------------------------------------------------------------------------

/// The AI review panel: the model dropdown, the Run Review button (disabled
/// while a run is in flight), and the rendered result.
#[component]
fn ReviewPanel(models: Option<Result<Vec<String>, ServerFnError>>) -> Element {
    // The chosen model id (the dropdown selection). Seeded to the first allowed
    // model once the list resolves.
    let mut selected_model = use_signal(String::new);
    // Whether a run is in flight (debounces the button against double-submit).
    let mut running = use_signal(|| false);
    // The latest review result (or an error string for display).
    let mut result = use_signal(|| None::<Result<ReviewResultDto, String>>);
    // Saved reviews (backlog item 25), reloaded after each new run.
    let mut past = use_resource(move || async move { list_past_reviews().await });

    // Select the first allowed model when the list resolves and nothing valid
    // is selected: at first load, and after a tier pick (backlog item 29)
    // replaces the selected model in the list, which would otherwise leave a
    // model the server no longer allows selected.
    let model_list: Vec<String> = match &models {
        Some(Ok(list)) => list.clone(),
        _ => Vec::new(),
    };
    let selection_is_stale = !model_list.contains(&*selected_model.peek());
    if selection_is_stale && let Some(first) = model_list.first() {
        selected_model.set(first.clone());
    }

    let on_run = move |_| {
        if *running.read() {
            return; // already running — debounce.
        }
        let model = selected_model.read().clone();
        if model.is_empty() {
            return;
        }
        running.set(true);
        // Clear the last result first: a retry after a failure must not keep
        // showing the OLD error while it runs (owner, 2026-12-11: the error
        // stayed up and read as the new run's outcome).
        result.set(None);
        spawn(async move {
            let outcome = run_review(model).await.map_err(|e| server_message(&e));
            let saved = outcome.is_ok();
            result.set(Some(outcome));
            running.set(false);
            if saved {
                past.restart();
            }
        });
    };

    let mut on_open_past = move |run_id: uuid::Uuid| {
        if *running.read() {
            return;
        }
        running.set(true);
        result.set(None);
        spawn(async move {
            let outcome = open_past_review(run_id)
                .await
                .map_err(|e| server_message(&e));
            result.set(Some(outcome));
            running.set(false);
        });
    };

    rsx! {
        section { class: "portfolio-ai-review",
            h2 { "AI review" }

            {match &models {
                None => rsx! { p { class: "loading-text", "Loading available models…" } },
                Some(Err(_)) => rsx! {
                    p { class: "error-text",
                        "AI review is not available (no models configured)." }
                },
                Some(Ok(list)) if list.is_empty() => rsx! {
                    p { class: "error-text", "No review models are configured." }
                },
                Some(Ok(list)) => {
                    let list = list.clone();
                    rsx! {
                        div { class: "ai-review-controls",
                            label { r#for: "model-select", "Model: " }
                            select {
                                id: "model-select",
                                value: "{selected_model}",
                                disabled: *running.read(),
                                onchange: move |e| selected_model.set(e.value()),
                                // `selected` on the option too: when a tier pick
                                // swaps the list, the browser otherwise keeps the old
                                // position and shows a model that will not run.
                                for m in list {
                                    option {
                                        key: "{m}",
                                        value: "{m}",
                                        selected: *selected_model.read() == m,
                                        "{m}"
                                    }
                                }
                            }
                            button {
                                class: "run-review-button",
                                disabled: *running.read() || selected_model.read().is_empty(),
                                onclick: on_run,
                                {if *running.read() { "Running…" } else { "Run Review" }}
                            }
                        }
                    }
                }
            }}

            {match &*past.read() {
                Some(Ok(list)) if !list.is_empty() => {
                    let list = list.clone();
                    rsx! {
                        details { class: "past-reviews",
                            summary { "Past reviews ({list.len()})" }
                            ul { class: "past-review-list",
                                for row in list {
                                    li { key: "{row.run_id}",
                                        button {
                                            class: "past-review-open",
                                            disabled: *running.read(),
                                            onclick: move |_| on_open_past(row.run_id),
                                            span { class: "past-review-when", "{row.when}" }
                                            span { class: "past-review-title", "{row.title}" }
                                            span { class: "past-review-model", "{row.model_id}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Some(Err(_)) => rsx! {
                    p { class: "muted-text", "Past reviews could not be loaded." }
                },
                _ => rsx! {},
            }}

            {match &*result.read() {
                None if *running.read() => rsx! {
                    p { class: "loading-text review-running",
                        "Writing the review… if Gemini is busy this retries and then tries \
                         the next model, so it can take a minute or two." }
                },
                None => rsx! {},
                Some(Err(msg)) => rsx! {
                    p { class: "error-text", "Review failed: {msg}" }
                },
                Some(Ok(review)) => rsx! { ReviewResult { review: review.clone() } },
            }}
        }
    }
}

/// The server's own message from a failed server call, without the
/// "error running server function:" wrapper and status suffix that
/// `ServerFnError`'s `Display` adds.
fn server_message(e: &ServerFnError) -> String {
    match e {
        ServerFnError::ServerError { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

/// Render a completed review result: the terminal-state banner, the insight
/// cards, and the always-present standing disclaimer.
#[component]
fn ReviewResult(review: ReviewResultDto) -> Element {
    rsx! {
        div { class: "review-result",
            if let Some(from) = &review.from_label {
                p { class: "review-banner review-from-label", "{from}. The news below is from that day, not today." }
            }
            TerminalStateBanner { state: review.terminal_state.clone() }
            if let Some(note) = &review.fallback_note {
                p { class: "review-banner banner-info review-fallback-note", "{note}" }
            } else if !review.model_id.is_empty() {
                p { class: "review-model", "Written by {review.model_id}." }
            }

            if review.recommendations.is_empty() {
                p { class: "empty-text",
                    "No verifiable recommendations were produced for this run." }
            } else {
                div { class: "insight-cards",
                    for (i, rec) in review.recommendations.iter().enumerate() {
                        InsightCard {
                            key: "{i}",
                            rec: rec.clone(),
                            news: review.news.clone(),
                            market_news: review.market_news.clone(),
                        }
                    }
                }
            }

            // Same-day headlines and Google Search research (Phase 7).
            super::review_market_news::ReviewMarketNews {
                news: review.news.clone(),
                market_news: review.market_news.clone(),
                web_research: review.web_research.clone(),
                web_research_note: review.web_research_note.clone(),
            }

            // The standing not-financial-advice disclaimer (N3) — always rendered.
            p { class: "review-disclaimer", "{review.disclaimer}" }
        }
    }
}

/// A human banner for the run's terminal state.
#[component]
fn TerminalStateBanner(state: ReviewTerminalStateDto) -> Element {
    let (class, text) = match state {
        ReviewTerminalStateDto::Completed => ("banner-ok", "Review complete."),
        ReviewTerminalStateDto::NoVerifiableInsights => (
            "banner-warn",
            "The model produced no verifiable insights for your portfolio.",
        ),
        ReviewTerminalStateDto::EmptyPortfolio => (
            "banner-info",
            "Your portfolio is empty — add holdings or cash balances to get a review.",
        ),
        ReviewTerminalStateDto::MalformedOutput => (
            "banner-error",
            "The model returned output that could not be parsed; nothing was shown.",
        ),
    };
    rsx! {
        p { class: "review-banner {class}", "{text}" }
    }
}

/// One recommendation card: title, confidence, aggregate badge, per-claim badges,
/// and any deterministic tax note.
#[component]
fn InsightCard(
    rec: RecommendationDto,
    news: Vec<crate::services::portfolio_review::ReviewNewsDto>,
    market_news: Vec<crate::services::portfolio_review::ReviewNewsDto>,
) -> Element {
    rsx! {
        article { class: "insight-card",
            header { class: "insight-card-header",
                h3 { "{rec.title}" }
                ValidationBadge { badge: rec.badge.clone() }
                span { class: "confidence-indicator confidence-{rec.confidence}",
                    "confidence: {rec.confidence}" }
            }
            super::review_text::ReviewText {
                text: rec.rationale.clone(),
                news,
                market_news,
            }

            if !rec.claims.is_empty() {
                ul { class: "insight-claims",
                    for (i, claim) in rec.claims.iter().enumerate() {
                        li { key: "{i}", class: "insight-claim",
                            span { class: "claim-subject", "{claim.subject}" }
                            span { class: "claim-value", " — {claim.cited_value}" }
                            if let Some(pct) = &claim.cited_percentage {
                                span { class: "claim-pct", " ({pct})" }
                            }
                            ValidationBadge { badge: claim.badge.clone() }
                        }
                    }
                }
            }

            if let Some(note) = &rec.tax_note {
                p { class: "insight-tax-note", "{note}" }
            }
        }
    }
}

/// A verified / unverified validation badge (human reason rendered server-side).
#[component]
fn ValidationBadge(badge: ValidationBadgeDto) -> Element {
    match badge {
        ValidationBadgeDto::Verified => rsx! {
            span { class: "badge badge-verified", "verified" }
        },
        ValidationBadgeDto::Unverified { reason } => rsx! {
            span { class: "badge badge-unverified", title: "{reason}", "unverified: {reason}" }
        },
    }
}

// ---------------------------------------------------------------------------
// Phase 6: read-only chorale Table of the priced snapshot positions
// ---------------------------------------------------------------------------

/// A flattened priced-position row retained for regression tests.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
struct PricedRow {
    #[allow(dead_code)]
    ticker: String,
    #[allow(dead_code)]
    account: String,
    #[allow(dead_code)]
    shares: String,
    price: String,
    market_value: String,
    pct: String,
    stale: bool,
    estimated_badge: String,
}

#[cfg(test)]
impl PricedRow {
    fn from_dto(p: &PricedPositionDto) -> Self {
        let dash = || "—".to_owned();
        Self {
            ticker: p.ticker.clone(),
            account: p.account_label.clone(),
            shares: p.shares.clone(),
            price: p.price.clone().unwrap_or_else(dash),
            market_value: p.market_value.clone().unwrap_or_else(dash),
            pct: p
                .pct_of_portfolio
                .clone()
                .map_or_else(dash, |v| format!("{v}%")),
            stale: p.is_stale,
            // The server already rendered the human badge (or None for a confirmed
            // baseline); render it verbatim or empty.
            estimated_badge: p.estimated_badge.clone().unwrap_or_default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Account grouping helper
// ---------------------------------------------------------------------------

/// Group the positions by `account_label`, preserving stable order (accounts in
/// first-seen order; rows within an account in load order). Pure so it is
/// unit-tested directly (`ORCH-NEW-PATH-TESTS-1`).
#[must_use]
fn group_by_account(rows: &[PositionDto]) -> Vec<(String, Vec<PositionDto>)> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, Vec<PositionDto>> =
        std::collections::HashMap::new();
    for p in rows {
        if !groups.contains_key(&p.account_label) {
            order.push(p.account_label.clone());
        }
        groups
            .entry(p.account_label.clone())
            .or_default()
            .push(p.clone());
    }
    order
        .into_iter()
        .map(|label| {
            let rows = groups.remove(&label).unwrap_or_default();
            (label, rows)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Phase 7.4: simple line-parser unit-test helper (retained for regression tests)
// ---------------------------------------------------------------------------

#[cfg(test)]
#[must_use]
fn parse_upload_text(text: &str) -> Vec<crate::services::portfolio_review::UploadedPositionDto> {
    use crate::services::portfolio_review::UploadedPositionDto;
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter_map(|line| {
            let mut cols = line.split(',').map(str::trim);
            let ticker = cols.next().filter(|t| !t.is_empty())?.to_owned();
            let shares = cols.next().filter(|s| !s.is_empty())?.to_owned();
            let cost_basis = cols.next().map(ToOwned::to_owned).filter(|s| !s.is_empty());
            Some(UploadedPositionDto {
                ticker,
                shares,
                cost_basis,
                unit_price: None,
            })
        })
        .collect()
}

/// Exact-Decimal summary of non-budget cash accounts, split into Personal
/// (checking/savings) vs. Investment (brokerage) cash (`BUDGET-CASH-1`,
/// `BUDGET-MONEY-1`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct CashBalanceSummary {
    total_cash: String,
    personal_cash: String,
    investment_cash: String,
    reserved_buffer: String,
    available_cash: String,
}

/// The cash balance recorded under `account_label` (exact `Decimal`,
/// `BUDGET-MONEY-1`); zero when the account has none.
fn account_cash(rows: &[CashBalanceDto], account_label: &str) -> Decimal {
    rows.iter()
        .filter(|row| row.account_label == account_label)
        .filter_map(|row| Decimal::from_str(row.balance.trim()).ok())
        .sum()
}

#[cfg(test)]
#[must_use]
fn summarize_cash_balances(rows: &[CashBalanceDto]) -> CashBalanceSummary {
    summarize_cash_balances_split(rows, &[])
}

#[must_use]
fn summarize_cash_balances_split(
    rows: &[CashBalanceDto],
    positions: &[PositionDto],
) -> CashBalanceSummary {
    let investment_accounts: BTreeSet<&str> =
        positions.iter().map(|p| p.account_label.as_str()).collect();
    let mut total = Decimal::ZERO;
    let mut personal = Decimal::ZERO;
    let mut investment = Decimal::ZERO;
    let mut reserved = Decimal::ZERO;
    for b in rows {
        if let Ok(val) = Decimal::from_str(b.balance.trim()) {
            total += val;
            if investment_accounts.contains(b.account_label.as_str()) {
                investment += val;
            } else {
                personal += val;
            }
            if b.reserved {
                reserved += val;
            }
        }
    }
    let available = total - reserved;
    CashBalanceSummary {
        total_cash: format!("{total:.2}"),
        personal_cash: format!("{personal:.2}"),
        investment_cash: format!("{investment:.2}"),
        reserved_buffer: format!("{reserved:.2}"),
        available_cash: format!("{available:.2}"),
    }
}

/// Sum the reserved balances exactly (`rust_decimal`, no `f64` —
/// `BUDGET-MONEY-1`). A balance whose string fails to parse is skipped (it should
/// not happen: the server rendered it from an exact `Money`).
#[cfg(test)]
#[must_use]
fn reserved_buffer_total(rows: &[CashBalanceDto]) -> String {
    let total: Decimal = rows
        .iter()
        .filter(|b| b.reserved)
        .filter_map(|b| Decimal::from_str(b.balance.trim()).ok())
        .sum();
    total.to_string()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn balance(label: &str, amount: &str, reserved: bool) -> CashBalanceDto {
        CashBalanceDto {
            id: None,
            account_label: label.to_owned(),
            balance: amount.to_owned(),
            reserved,
        }
    }

    #[test]
    fn account_cash_is_the_exact_balance_under_that_label_only() {
        let rows = vec![
            balance("Charles Schwab ••••166", "320.28", false),
            balance("Morgan Stanley ••••3329", "21.31", false),
        ];
        assert_eq!(
            account_cash(&rows, "Charles Schwab ••••166"),
            Decimal::from_str("320.28").unwrap()
        );
        assert_eq!(account_cash(&rows, "Fidelity ••••85966"), Decimal::ZERO);
    }

    #[test]
    fn summarize_cash_balances_computes_exact_available_cash() {
        let rows = vec![
            balance("BoA Checking", "4250.55", false),
            balance("Emergency Savings", "10000.00", true),
            balance("Brokerage Cash", "749.48", false),
        ];
        let summary = summarize_cash_balances(&rows);
        assert_eq!(summary.total_cash, "15000.03");
        assert_eq!(summary.reserved_buffer, "10000.00");
        assert_eq!(summary.available_cash, "5000.03");
    }

    #[test]
    fn summarize_cash_balances_splits_personal_vs_investment_cash() {
        let cash = vec![
            balance("Bank of America ••••4821", "4250.55", false),
            balance("Morgan Stanley ••••3329", "1193.65", false),
        ];
        let pos = vec![position_dto("VOO", "Morgan Stanley ••••3329", true)];
        let summary = summarize_cash_balances_split(&cash, &pos);
        assert_eq!(summary.total_cash, "5444.20");
        assert_eq!(summary.personal_cash, "4250.55");
        assert_eq!(summary.investment_cash, "1193.65");
    }

    #[test]
    fn buffer_total_sums_only_reserved_balances() {
        let rows = vec![
            balance("Emergency", "5000.00", true),
            balance("Checking", "1200.50", false),
            balance("Reserve 2", "300.25", true),
        ];
        // Only the two reserved sum: 5000.00 + 300.25 = 5300.25.
        assert_eq!(reserved_buffer_total(&rows), "5300.25");
    }

    #[test]
    fn buffer_total_is_zero_with_no_reserved() {
        let rows = vec![balance("Checking", "1200.50", false)];
        assert_eq!(reserved_buffer_total(&rows), "0");
    }

    fn priced_dto(ticker: &str, mv: Option<&str>, stale: bool) -> PricedPositionDto {
        PricedPositionDto {
            ticker: ticker.to_owned(),
            account_label: "Brokerage".to_owned(),
            account_type: "investment".to_owned(),
            shares: "10".to_owned(),
            price: mv.map(|_| "180.00".to_owned()),
            provenance: mv.map(|_| "market:finnhub".to_owned()),
            as_of: mv.map(|_| "2026-06-11T12:00:00Z".to_owned()),
            market_value: mv.map(ToOwned::to_owned),
            pct_of_portfolio: mv.map(|_| "41.9".to_owned()),
            is_stale: stale,
            shares_estimated: false,
            estimated_badge: None,
            cost_basis: None,
            unrealized_gain_loss: None,
            unrealized_gain_loss_pct: None,
            daily_change: None,
            daily_change_pct: None,
            annual_div_per_share: None,
            current_yield_pct: None,
            drip_enabled: false,
        }
    }

    #[test]
    fn aggregate_account_summary_rolls_up_gain_daily_change_and_yield() {
        let mut p1 = priced_dto("VOO", Some("5000.00"), false);
        p1.account_label = "Morgan Stanley ••••3329".to_owned();
        p1.shares = "10".to_owned();
        p1.cost_basis = Some("4000.00".to_owned());
        p1.daily_change = Some("50.00".to_owned());
        p1.annual_div_per_share = Some("6.50".to_owned());

        let cash = vec![balance("Morgan Stanley ••••3329", "500.00", false)];
        let summaries = crate::services::portfolio_review::compute_account_summaries(&[p1], &cash);
        assert_eq!(summaries.len(), 1);
        let s = &summaries[0];
        assert_eq!(s.market_value, "5500.00");
        assert_eq!(s.adjusted_cost.as_deref(), Some("4000.00"));
        assert_eq!(s.unrealized_gain_loss.as_deref(), Some("1000.00"));
        assert_eq!(s.unrealized_gain_loss_pct.as_deref(), Some("25.00"));
        assert_eq!(s.today_change.as_deref(), Some("50.00"));
        assert_eq!(s.est_annual_div.as_deref(), Some("65.00"));
    }

    #[test]
    fn unpriced_holding_with_cost_basis_does_not_show_negative_100_pct() {
        let mut p = priced_dto("PLANFUND", None, true);
        p.account_label = "Fidelity ••••85966".to_owned();
        p.cost_basis = Some("21000.00".to_owned());

        let summaries = crate::services::portfolio_review::compute_account_summaries(&[p], &[]);
        assert_eq!(summaries.len(), 1);
        let s = &summaries[0];
        assert_eq!(s.adjusted_cost.as_deref(), Some("21000.00"));
        assert_eq!(s.unrealized_gain_loss, None);
        assert_eq!(s.unrealized_gain_loss_pct, None);
    }

    #[test]
    fn priced_row_renders_dashes_for_unresolved_and_pct_suffix() {
        let resolved = PricedRow::from_dto(&priced_dto("AAPL", Some("1800.00"), false));
        assert_eq!(resolved.market_value, "1800.00");
        assert_eq!(resolved.pct, "41.9%");
        assert!(!resolved.stale);
        // A confirmed baseline carries no estimated badge.
        assert_eq!(resolved.estimated_badge, "");

        let unresolved = PricedRow::from_dto(&priced_dto("NVDA", None, true));
        assert_eq!(unresolved.price, "—");
        assert_eq!(unresolved.market_value, "—");
        assert_eq!(unresolved.pct, "—");
        assert!(unresolved.stale);
    }

    #[test]
    fn priced_row_carries_estimated_badge_verbatim() {
        let mut dto = priced_dto("AAPL", Some("1800.00"), false);
        dto.shares_estimated = true;
        dto.estimated_badge =
            Some("estimated · 2 dividends reinvested since last upload".to_owned());
        let row = PricedRow::from_dto(&dto);
        assert_eq!(
            row.estimated_badge,
            "estimated · 2 dividends reinvested since last upload"
        );
    }

    // -- Phase 7.4: account grouping + upload parsing -------------------------

    fn position_dto(ticker: &str, account: &str, drip: bool) -> PositionDto {
        PositionDto {
            id: uuid::Uuid::new_v4(),
            ticker: ticker.to_owned(),
            account_label: account.to_owned(),
            account_type: "investment".to_owned(),
            shares: "10".to_owned(),
            cost_basis: None,
            drip_enabled: drip,
        }
    }

    #[test]
    fn group_by_account_groups_and_preserves_first_seen_order() {
        let rows = vec![
            position_dto("AAPL", "Brokerage", false),
            position_dto("VTI", "Roth", true),
            position_dto("MSFT", "Brokerage", false),
        ];
        let grouped = group_by_account(&rows);
        assert_eq!(grouped.len(), 2);
        // Brokerage seen first, then Roth.
        assert_eq!(grouped[0].0, "Brokerage");
        assert_eq!(grouped[0].1.len(), 2, "AAPL + MSFT under Brokerage");
        assert_eq!(grouped[1].0, "Roth");
        assert_eq!(grouped[1].1.len(), 1);
        assert!(grouped[1].1[0].drip_enabled, "Roth VTI drip flag carried");
    }

    #[test]
    fn parse_upload_text_reads_ticker_shares_and_optional_cost_basis() {
        let text = "AAPL, 10\nMSFT, 5, 1500.00\n\n  NVDA ,3 \n";
        let parsed = parse_upload_text(text);
        assert_eq!(parsed.len(), 3, "blank lines skipped");
        assert_eq!(parsed[0].ticker, "AAPL");
        assert_eq!(parsed[0].shares, "10");
        assert_eq!(parsed[0].cost_basis, None);
        assert_eq!(parsed[1].cost_basis, Some("1500.00".to_owned()));
        // Whitespace trimmed per column.
        assert_eq!(parsed[2].ticker, "NVDA");
        assert_eq!(parsed[2].shares, "3");
    }

    #[test]
    fn parse_upload_text_skips_lines_missing_shares() {
        // A ticker with no shares column is not a valid holding line.
        let parsed = parse_upload_text("AAPL\nMSFT, 5");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].ticker, "MSFT");
    }
}
