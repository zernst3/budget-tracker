//! AI Portfolio Insights — server functions + wire DTOs (`RUST-DIOXUS-9`,
//! `BUDGET-AUTH-GATE-1`, `ARCH-API-DTOS-1`, `RUST-DIOXUS-10`).
//!
//! The server-function surface for the manual positions / cash-balances UI and
//! (in later phases) the grounding snapshot + review run. Eight `#[server]`
//! functions, each gated by [`require_authed_user`] FIRST
//! (`BUDGET-AUTH-GATE-1`) and returning serde DTOs only — raw domain
//! discriminants / `UnverifiedReason` codes NEVER cross to the client
//! (`RUST-DIOXUS-10`).
//!
//! ## Phase status (`docs/AI_FEATURE_DESIGN.md`)
//!
//! - **Phase 2:** the six position/balance CRUD functions are live.
//! - **Phase 3:** [`portfolio_snapshot`] goes live (market-data fan-out).
//! - **Phase 6 (this phase):** [`run_review`] gets its body (the real review
//!   pipeline: validate the chosen model against the allow-list, build the
//!   use-case for mock or real `GeminiAdvisor`, persist the audit run, map to
//!   [`ReviewResultDto`] via [`review_run_to_dto`]); [`list_models`] exposes the
//!   model-id allow-list for the dropdown (locked decision #1).
//!
//! ## Money representation (`BUDGET-MONEY-1`)
//!
//! Every monetary DTO field is a decimal STRING (`Money`'s exact `Decimal`
//! rendered via `to_string`), not an `f64`. The server parses the string back
//! through `Money::try_parse` on the write path; no float is ever computed. The
//! view formats the string for display.
//!
//! ## DTO mapper location (judgment call, documented)
//!
//! `docs/AI_FEATURE_DESIGN.md §Phase 2` lists the position/cash DTO mappers under
//! a new `budget-mappers/src/portfolio.rs`. That crate maps `SeaORM Model ↔
//! domain` and depends on `sea-orm` (NOT WASM-clean), while these DTOs must be
//! WASM-clean (they cross to the client) and `budget-ui` does not depend on
//! `budget-mappers`. So — matching the established `services::ledger` /
//! `services::triage` convention, where domain→DTO conversion lives beside the
//! server function — the pure conversion helpers ([`position_to_dto`],
//! [`add_position_dto_to_domain`], [`cash_balance_to_dto`]) live here and are
//! unit-tested directly.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// DTOs (serde, WASM-clean; Money rendered as String — BUDGET-MONEY-1)
// ---------------------------------------------------------------------------

/// A stored position, rendered for the read-only positions table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionDto {
    /// Stable position id (the edit/delete target).
    pub id: Uuid,
    /// The ticker symbol (already validated upstream).
    pub ticker: String,
    /// Human label for the holding's account.
    pub account_label: String,
    /// The account type as a `snake_case` string (`"investment"` etc.).
    pub account_type: String,
    /// Share count as a decimal string (a COUNT, not money — `BUDGET-MONEY-1`).
    pub shares: String,
    /// Optional cost basis as a decimal string; `None` if unset.
    pub cost_basis: Option<String>,
    /// The per-position DRIP toggle (Phase 7, §2.7). Drives the inline checkbox;
    /// persists across uploads for surviving positions.
    pub drip_enabled: bool,
}

/// The add/edit position form payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddPositionDto {
    /// The ticker symbol (re-validated server-side via `Ticker::try_new`).
    pub ticker: String,
    /// Human label for the holding's account.
    pub account_label: String,
    /// The account type as a `snake_case` string.
    pub account_type: String,
    /// Share count as a decimal string.
    pub shares: String,
    /// Optional cost basis as a decimal string.
    pub cost_basis: Option<String>,
}

/// One incoming holding in a per-account upload (`{ticker, shares, cost_basis?}`,
/// §2.7/§6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UploadedPositionDto {
    /// The ticker symbol (re-validated server-side via `Ticker::try_new`).
    pub ticker: String,
    /// Share count as a decimal string (a COUNT, not money — `BUDGET-MONEY-1`).
    pub shares: String,
    /// Optional cost basis as a decimal string.
    pub cost_basis: Option<String>,
    /// Optional CSV-derived unit price (`market_value / shares`) stored as a
    /// generalized fallback for holdings without a live market ticker (e.g.
    /// 401(k) CIT funds), scaled by S&P 500 (`SPY`) swings since upload.
    #[serde(default)]
    pub unit_price: Option<String>,
}

/// The per-account upload payload (`§2.7/§6`): an `account_label` + the holdings
/// in that ONE account. The server upserts these scoped to that account only —
/// other accounts are never touched, and surviving positions keep their
/// `drip_enabled` config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountUploadDto {
    /// The single account this upload reconciles (e.g. `"Brokerage"`).
    pub account_label: String,
    /// The account type as a `snake_case` string (applied to NEW holdings).
    pub account_type: String,
    /// The holdings in this account (the confirmed baseline).
    pub positions: Vec<UploadedPositionDto>,
}

/// A cash balance, for the read/write balances surface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CashBalanceDto {
    /// Stable row id; `None` on a fresh upsert payload (server resolves by the
    /// `(user, account_label)` natural key).
    pub id: Option<Uuid>,
    /// Human label for the cash account.
    pub account_label: String,
    /// The balance as a decimal string (`BUDGET-CASH-1`: a stock, never a flow).
    pub balance: String,
    /// `true` => a reserved buffer (sums into the snapshot buffer total).
    pub reserved: bool,
}

/// A priced position for the snapshot table (Phase 3 populates this).
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PricedPositionDto {
    /// The ticker symbol.
    pub ticker: String,
    /// Human account label.
    pub account_label: String,
    /// Account type, `snake_case`.
    pub account_type: String,
    /// Share count as a decimal string.
    pub shares: String,
    /// Resolved per-share price as a decimal string; `None` when unresolved.
    pub price: Option<String>,
    /// Price provenance (`"market:finnhub"` / `"manual"`); `None` when unresolved.
    pub provenance: Option<String>,
    /// Quote observation instant (RFC3339); `None` when unresolved.
    pub as_of: Option<String>,
    /// `shares * price` as a decimal string; `None` when unresolved.
    pub market_value: Option<String>,
    /// `% of portfolio` rendered to 1 dp (e.g. `"41.9"`); `None` when unresolved.
    pub pct_of_portfolio: Option<String>,
    /// `true` when the quote is absent/old (degraded position).
    pub is_stale: bool,
    /// `true` when the share count is a DRIP estimate accreted since the last
    /// upload (not the confirmed baseline). Drives the "estimated since last
    /// upload" badge so nothing estimated renders as confirmed (`BUDGET-AI-1`,
    /// §2.5/§8).
    pub shares_estimated: bool,
    /// A pre-rendered HUMAN badge label when the shares are estimated (e.g.
    /// `"estimated · 2 dividends since last upload"`); `None` when the count is
    /// the confirmed `Uploaded` baseline. The raw `ShareProvenance` discriminant
    /// never crosses to the client (`RUST-DIOXUS-10`).
    pub estimated_badge: Option<String>,
    /// Adjusted cost basis as a decimal string; `None` when unrecorded.
    #[serde(default)]
    pub cost_basis: Option<String>,
    /// Unrealized gain/loss (`market_value - cost_basis`) as a decimal string.
    #[serde(default)]
    pub unrealized_gain_loss: Option<String>,
    /// Unrealized gain/loss % (`(mv - cb) / cb * 100`, 2 dp) as a decimal string.
    #[serde(default)]
    pub unrealized_gain_loss_pct: Option<String>,
    /// Today's total dollar change for this holding (`shares * daily_change`).
    #[serde(default)]
    pub daily_change: Option<String>,
    /// Today's percentage change (`daily_change_pct`, 2 dp).
    #[serde(default)]
    pub daily_change_pct: Option<String>,
    /// Trailing 12-month dividend per share in USD, when dividend history exists.
    #[serde(default)]
    pub annual_div_per_share: Option<String>,
    /// Current yield % (`annual_div_per_share / price * 100`, 2 dp).
    #[serde(default)]
    pub current_yield_pct: Option<String>,
    /// Whether DRIP is enabled for this holding.
    #[serde(default)]
    pub drip_enabled: bool,
}

/// Account-level aggregate summary row for the **Aggregate Account Summary**
/// table view on `/portfolio` (`BUDGET-MONEY-1` exact decimal strings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountSummaryRowDto {
    /// Human account label (e.g. `"Morgan Stanley ••••3329"`).
    pub account_label: String,
    /// Account type (`"investment"`, `"checking"`, etc.).
    pub account_type: String,
    /// Number of equity holdings in this account (`0` for cash-only accounts).
    pub holding_count: usize,
    /// Total market value (resolved holdings market value + cash balance).
    pub market_value: String,
    /// Cash balance component for this account, if any.
    pub cash_balance: Option<String>,
    /// Sum of today's dollar change across holdings in this account (when quotes
    /// provide daily change).
    pub today_change: Option<String>,
    /// Account-level daily percentage change (2 dp).
    pub today_change_pct: Option<String>,
    /// Total adjusted cost basis across holdings with recorded cost basis.
    pub adjusted_cost: Option<String>,
    /// Account-level unrealized gain/loss (`holdings_mv - adjusted_cost`).
    pub unrealized_gain_loss: Option<String>,
    /// Account-level unrealized gain/loss % (2 dp).
    pub unrealized_gain_loss_pct: Option<String>,
    /// Estimated annual dividend income (`sum(shares * annual_div_per_share)`).
    pub est_annual_div: Option<String>,
    /// Account-level current yield % (`est_annual_div / market_value * 100`, 2 dp).
    pub current_yield_pct: Option<String>,
    /// `true` when any holding in this account uses estimated shares (DRIP /
    /// payroll) or an estimated price (S&P 500 proxy / CSV baseline).
    #[serde(default)]
    pub has_estimates: bool,
    /// Human-readable reason for the `(Est.)` badge tooltip.
    #[serde(default)]
    pub estimate_reason: Option<String>,
    /// Positive dollar amount of cash on this account that is inaccessible
    /// (pending outflows + untriaged settled inflows + positive held money),
    /// already subtracted from `market_value` so the primary figure shows
    /// usable cash.
    #[serde(default)]
    pub unavailable_cash: Option<String>,
    /// Tooltip breakdown of `unavailable_cash` (pending / untriaged / held).
    #[serde(default)]
    pub unavailable_reason: Option<String>,
}

/// Aggregate net worth, all fields decimal strings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetWorthDto {
    /// Sum of all cash balances.
    pub total_cash: String,
    /// Sum of resolved position market values.
    pub total_positions: String,
    /// Liabilities (unpaid committed + held for others + untriaged inflows).
    pub liabilities: String,
    /// `total_cash + total_positions - liabilities`.
    pub total: String,
    /// Unpaid committed expenses + active spread-payment obligations.
    #[serde(default)]
    pub unpaid_committed: Option<String>,
    /// Positive held-money balances held for others (e.g. security deposit).
    #[serde(default)]
    pub held_owed: Option<String>,
    /// Positive untriaged settled inflows not yet classified.
    #[serde(default)]
    pub untriaged_inflows: Option<String>,
}

/// The assembled grounding snapshot, rendered for the snapshot view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioSnapshotDto {
    /// Priced holdings.
    pub positions: Vec<PricedPositionDto>,
    /// All cash balances.
    pub cash_balances: Vec<CashBalanceDto>,
    /// Sum of reserved balances (the buffer).
    pub buffer_total: String,
    /// Aggregate net worth.
    pub net_worth: NetWorthDto,
    /// Sum of resolved market values.
    pub total_invested: String,
    /// Account-level aggregate summaries for the Aggregate Account Summary view.
    #[serde(default)]
    pub account_summaries: Vec<AccountSummaryRowDto>,
    /// Snapshot capture instant (RFC3339).
    pub captured_at: String,
}

/// A reconciled claim, with its validation badge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClaimDto {
    /// Pre-rendered human subject string (`"AAPL market value"` etc.). Raw
    /// discriminants never cross to the client (`RUST-DIOXUS-10`).
    pub subject: String,
    /// The cited figure as a decimal string.
    pub cited_value: String,
    /// Optional cited `% of portfolio` as a decimal string.
    pub cited_percentage: Option<String>,
    /// The reconciliation badge for this claim.
    pub badge: ValidationBadgeDto,
}

/// The reconciliation badge (verified / unverified-with-human-reason).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ValidationBadgeDto {
    /// The claim reconciled.
    Verified,
    /// The claim did not reconcile; `reason` is a human string (rendered at the
    /// server boundary, `RUST-DIOXUS-10`).
    Unverified {
        /// Human-readable reason.
        reason: String,
    },
}

/// A recommendation card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecommendationDto {
    /// Headline.
    pub title: String,
    /// Supporting prose.
    pub rationale: String,
    /// Model self-reported confidence (`"high"`/`"medium"`/`"low"`) — display
    /// only, never reconciled (`§added 2026-06-11`).
    pub confidence: String,
    /// The recommendation's aggregate badge (worst across its claims).
    pub badge: ValidationBadgeDto,
    /// The reconciled claims.
    pub claims: Vec<ClaimDto>,
    /// Optional deterministically-computed tax note (Phase 6).
    pub tax_note: Option<String>,
}

/// The terminal state of a review run, for the result screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ReviewTerminalStateDto {
    /// ≥1 verifiable recommendation.
    Completed,
    /// Valid JSON, zero recs / zero verifiable.
    NoVerifiableInsights,
    /// Short-circuit before the model call.
    EmptyPortfolio,
    /// Parse failure.
    MalformedOutput,
}

/// The full review result for the result screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewResultDto {
    /// The persisted run id.
    pub run_id: Uuid,
    /// The classified terminal state.
    pub terminal_state: ReviewTerminalStateDto,
    /// The recommendation cards (empty for empty/malformed runs).
    pub recommendations: Vec<RecommendationDto>,
    /// The standing not-financial-advice disclaimer (`N3`), rendered on every
    /// result. It is a `&'static str` constant ([`PORTFOLIO_REVIEW_DISCLAIMER`]),
    /// not user data, so it is NOT serialized across the wire — it is skipped and
    /// repopulated to the same constant on the client (which keeps the DTO
    /// `DeserializeOwned` for the `#[server]` boundary while honoring the locked
    /// `&'static str` field type).
    #[serde(skip, default = "default_disclaimer")]
    pub disclaimer: &'static str,
    /// The same-day headlines the review was given (non-citable context),
    /// linked so the owner can read each one.
    #[serde(default)]
    pub news: Vec<ReviewNewsDto>,
    /// The market-wide headlines the review was given (ticker is empty).
    #[serde(default)]
    pub market_news: Vec<ReviewNewsDto>,
    /// Google Search research for holdings that moved with no headline: shown
    /// unmodified, in its own block, with its Search Suggestions (Google's
    /// terms for grounded results). `None` when nothing was researched.
    #[serde(default)]
    pub web_research: Option<WebResearchDto>,
    /// Why there is no web research when one was attempted (nothing sourced
    /// found, or the search was unavailable).
    #[serde(default)]
    pub web_research_note: Option<String>,
    /// The model that wrote this review (`review_runs.model_id`).
    #[serde(default)]
    pub model_id: String,
    /// Set when the chosen model was busy and another one wrote the review
    /// (backlog item 26), e.g. "Written by gemini-3.8-flash because
    /// gemini-4-hydrogen was busy."
    #[serde(default)]
    pub fallback_note: Option<String>,
    /// Set when this is a saved review reopened from the list (backlog item
    /// 25), e.g. "Saved review from Dec 10, 2026, 3:31 PM ET", so old news is
    /// never mistaken for today's.
    #[serde(default)]
    pub from_label: Option<String>,
}

/// One row of the "Past reviews" list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PastReviewDto {
    /// The saved run's id (pass to `open_past_review`).
    pub run_id: Uuid,
    /// When it ran, in the home time zone, e.g. "Dec 10, 2026, 3:31 PM ET".
    pub when: String,
    /// The model that wrote it.
    pub model_id: String,
    /// The first card's title, or a short state label when it had none.
    pub title: String,
}

/// How many past reviews the list shows.
pub const PAST_REVIEWS_SHOWN: u64 = 50;

/// A UTC time as the home time zone's wall clock ("Dec 10, 2026, 3:31 PM ET").
#[cfg(feature = "server")]
#[must_use]
pub(crate) fn format_et(at: chrono::DateTime<chrono::Utc>) -> String {
    at.with_timezone(&chrono_tz::America::New_York)
        .format("%b %-d, %Y, %-I:%M %p ET")
        .to_string()
}

/// The list row for a saved run.
#[cfg(feature = "server")]
#[must_use]
pub(crate) fn past_review_to_dto(s: &budget_domain::portfolio::ReviewRunSummary) -> PastReviewDto {
    use budget_domain::portfolio::ReviewTerminalState as S;
    let title = s
        .first_title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| {
            match s.terminal_state {
                S::Completed | S::NoVerifiableInsights => "Review (no cards)",
                S::EmptyPortfolio => "Empty portfolio",
                S::MalformedOutput => "Unreadable model output",
            }
            .to_owned()
        });
    PastReviewDto {
        run_id: s.id.value(),
        when: format_et(s.occurred_at),
        model_id: s.model_id.clone(),
        title,
    }
}

/// The note shown when `answered` (the model that wrote the review) is not
/// the `chosen` one. `None` when the chosen model answered.
#[must_use]
pub fn fallback_note(chosen: &str, answered: &str) -> Option<String> {
    (chosen != answered && !answered.is_empty())
        .then(|| format!("Written by {answered} because {chosen} was busy."))
}

/// The message and status for a review that produced nothing. A busy or
/// out-of-quota Gemini gets a plain explanation; anything else keeps the
/// detail. Nothing is saved on these paths, so trying again is always safe.
#[cfg(feature = "server")]
#[must_use]
pub(crate) fn review_failure(err: &budget_app_services::ServiceError) -> (u16, String) {
    let text = err.to_string();
    if let Some(i) = text.find("gemini busy on every model: ") {
        let tried = &text[i + "gemini busy on every model: ".len()..];
        return (
            503,
            format!(
                "Gemini is overloaded right now, so no review was written. Tried: {tried}. \
                 Nothing was saved; try again in a few minutes."
            ),
        );
    }
    if let Some(i) = text.find("gemini refused every model: ") {
        let tried = &text[i + "gemini refused every model: ".len()..];
        return (
            429,
            format!(
                "The Gemini API quota refused every model, so no review was written. \
                 Tried: {tried}. Nothing was saved."
            ),
        );
    }
    (500, text)
}

/// One same-day headline shown under the review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewNewsDto {
    /// The holding.
    pub ticker: String,
    /// The provider's item id (the review cites it as `[news:ID]`).
    pub id: String,
    /// The headline.
    pub headline: String,
    /// The publisher.
    pub source: String,
    /// The article link.
    pub url: String,
    /// Publish time (RFC 3339, UTC).
    pub published_at: String,
}

/// A grounded Google Search answer, shown as is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebResearchDto {
    /// The answer text, unmodified.
    pub text: String,
    /// The pages it was grounded in.
    pub sources: Vec<WebSourceDto>,
    /// Google's Search Suggestions HTML, rendered in a sandboxed frame.
    pub search_suggestions_html: Option<String>,
}

/// One source page of a grounded answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSourceDto {
    /// The page title (the site name).
    pub title: String,
    /// The link.
    pub uri: String,
}

/// The serde default for [`ReviewResultDto::disclaimer`] — the standing
/// constant, so a deserialized result always carries the disclaimer.
#[must_use]
fn default_disclaimer() -> &'static str {
    PORTFOLIO_REVIEW_DISCLAIMER
}

/// The standing not-financial-advice disclaimer (`N3`) — rendered on every
/// review result.
pub const PORTFOLIO_REVIEW_DISCLAIMER: &str = "These insights are generated by an AI model and reconciled against your own \
     entered data. They are informational only and are NOT financial, investment, \
     or tax advice. Verify every figure and consult a licensed professional before \
     acting.";

// ---------------------------------------------------------------------------
// Pure domain<->DTO conversions (server-only; touch domain types)
// ---------------------------------------------------------------------------

/// Render a domain [`AccountType`](budget_domain::enums::AccountType) to its
/// `snake_case` wire string.
#[cfg(feature = "server")]
#[must_use]
pub fn account_type_to_string(t: budget_domain::enums::AccountType) -> &'static str {
    use budget_domain::enums::AccountType;
    match t {
        AccountType::Checking => "checking",
        AccountType::Credit => "credit",
        AccountType::Savings => "savings",
        AccountType::Investment => "investment",
        AccountType::Other => "other",
    }
}

/// Parse a `snake_case` account-type wire string back to the domain enum.
///
/// # Errors
/// Returns a human error string if the value is not a known account type.
#[cfg(feature = "server")]
pub fn account_type_from_string(s: &str) -> Result<budget_domain::enums::AccountType, String> {
    use budget_domain::enums::AccountType;
    match s {
        "checking" => Ok(AccountType::Checking),
        "credit" => Ok(AccountType::Credit),
        "savings" => Ok(AccountType::Savings),
        "investment" => Ok(AccountType::Investment),
        "other" => Ok(AccountType::Other),
        other => Err(format!("unknown account_type '{other}'")),
    }
}

/// Render a domain [`Position`](budget_domain::portfolio::Position) to a
/// [`PositionDto`].
#[cfg(feature = "server")]
#[must_use]
pub fn position_to_dto(p: &budget_domain::portfolio::Position) -> PositionDto {
    PositionDto {
        id: p.id.value(),
        ticker: p.ticker.as_str().to_owned(),
        account_label: p.account_label.clone(),
        account_type: account_type_to_string(p.account_type).to_owned(),
        shares: p.shares.to_string(),
        cost_basis: p.cost_basis.map(|m| m.as_decimal().to_string()),
        drip_enabled: p.drip_enabled,
    }
}

/// Build a domain [`Position`](budget_domain::portfolio::Position) from an
/// [`AddPositionDto`], supplying the persistence context (`id`, `user_id`,
/// timestamps) the form payload does not carry.
///
/// # Errors
/// Returns a human error string when the ticker fails validation, the
/// account-type string is unknown, or `shares`/`cost_basis` fail to parse as a
/// decimal.
#[cfg(feature = "server")]
pub fn add_position_dto_to_domain(
    id: budget_domain::ids::PositionId,
    user_id: budget_domain::ids::UserId,
    input: &AddPositionDto,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<budget_domain::portfolio::Position, String> {
    use budget_domain::money::Money;
    use budget_domain::portfolio::{Position, Ticker};
    use rust_decimal::Decimal;
    use std::str::FromStr;

    let ticker = Ticker::try_new(&input.ticker).map_err(|e| e.to_string())?;
    let account_type = account_type_from_string(&input.account_type)?;
    let shares = Decimal::from_str(input.shares.trim())
        .map_err(|e| format!("invalid shares '{}': {e}", input.shares))?;
    let cost_basis = match &input.cost_basis {
        None => None,
        Some(s) if s.trim().is_empty() => None,
        Some(s) => Some(Money::try_parse("cost_basis", s).map_err(|e| e.to_string())?),
    };
    Ok(Position {
        id,
        user_id,
        ticker,
        account_label: input.account_label.clone(),
        account_type,
        shares,
        cost_basis,
        // A newly-added holding: DRIP off by default (opt-in, §2.7); the baseline
        // as-of is the add instant (BUDGET-CUTOVER-1).
        drip_enabled: false,
        baseline_as_of: now,
        created_at: now,
        updated_at: now,
    })
}

/// Parse one [`UploadedPositionDto`] into a domain
/// [`UploadedPosition`](budget_domain::portfolio::UploadedPosition).
///
/// # Errors
/// Returns a human error string when the ticker fails validation or
/// `shares`/`cost_basis` fail to parse as a decimal.
#[cfg(feature = "server")]
pub fn uploaded_dto_to_domain(
    input: &UploadedPositionDto,
) -> Result<budget_domain::portfolio::UploadedPosition, String> {
    use budget_domain::money::Money;
    use budget_domain::portfolio::{Ticker, UploadedPosition};
    use rust_decimal::Decimal;
    use std::str::FromStr;

    let ticker = Ticker::try_new(&input.ticker).map_err(|e| e.to_string())?;
    let shares = Decimal::from_str(input.shares.trim())
        .map_err(|e| format!("invalid shares '{}': {e}", input.shares))?;
    let cost_basis = match &input.cost_basis {
        None => None,
        Some(s) if s.trim().is_empty() => None,
        Some(s) => Some(Money::try_parse("cost_basis", s).map_err(|e| e.to_string())?),
    };
    Ok(UploadedPosition {
        ticker,
        shares,
        cost_basis,
    })
}

/// Render a domain [`CashBalance`](budget_domain::portfolio::CashBalance) to a
/// [`CashBalanceDto`].
///
/// The domain value is `id`-free; the row id is supplied by the caller (the
/// server fn pulls it from the loaded entity when available).
#[cfg(feature = "server")]
#[must_use]
pub fn cash_balance_to_dto(
    id: Option<Uuid>,
    b: &budget_domain::portfolio::CashBalance,
) -> CashBalanceDto {
    CashBalanceDto {
        id,
        account_label: b.account_label.clone(),
        balance: b.balance.as_decimal().to_string(),
        reserved: b.reserved,
    }
}

/// Build a domain [`CashBalance`](budget_domain::portfolio::CashBalance) from a
/// [`CashBalanceDto`].
///
/// # Errors
/// Returns a human error string when `balance` does not parse as a decimal.
#[cfg(feature = "server")]
pub fn cash_balance_dto_to_domain(
    input: &CashBalanceDto,
) -> Result<budget_domain::portfolio::CashBalance, String> {
    use budget_domain::money::Money;
    use budget_domain::portfolio::CashBalance;

    let balance = Money::try_parse("balance", &input.balance).map_err(|e| e.to_string())?;
    Ok(CashBalance {
        account_label: input.account_label.clone(),
        balance,
        reserved: input.reserved,
    })
}

// ---------------------------------------------------------------------------
// Snapshot domain -> DTO (Phase 3)
// ---------------------------------------------------------------------------

/// A quote older than this is flagged stale (`is_stale`) in the snapshot DTO.
///
/// Not pinned by the design; chosen as 24h so an end-of-day quote shown the next
/// morning is flagged rather than silently presented as current. An absent quote
/// is always stale. (Reconciliation does not key off this flag — a degraded
/// position has `market_value: None`, which `reconcile` turns into
/// `MissingMarketData`; the flag is a UI signal only.)
#[cfg(feature = "server")]
const STALE_AFTER_HOURS: i64 = 24;

/// Render a domain [`PriceProvenance`](budget_domain::portfolio::PriceProvenance)
/// to a wire string (`"market:finnhub"` / `"manual"`).
#[cfg(feature = "server")]
#[must_use]
fn provenance_to_string(p: &budget_domain::portfolio::PriceProvenance) -> String {
    use budget_domain::portfolio::PriceProvenance;
    match p {
        PriceProvenance::Market { source } => format!("market:{source}"),
        PriceProvenance::Manual => "manual".to_owned(),
    }
}

/// Render a [`ShareProvenance`](budget_domain::portfolio::ShareProvenance) to the
/// `(shares_estimated, estimated_badge)` pair for the DTO (`RUST-DIOXUS-10`,
/// §2.5/§8). `Uploaded` → `(false, None)`; `DripEstimated` → `(true, Some(human
/// badge))`. The raw discriminant + the raw `events_applied`/`baseline_as_of`
/// internals never cross to the client; only the human string does.
#[cfg(feature = "server")]
#[must_use]
fn share_provenance_to_badge(
    provenance: &budget_domain::portfolio::ShareProvenance,
) -> (bool, Option<String>) {
    use budget_domain::portfolio::ShareProvenance;
    match provenance {
        ShareProvenance::Uploaded => (false, None),
        ShareProvenance::DripEstimated {
            events_applied,
            baseline_as_of,
        } => {
            let plural = if *events_applied == 1 {
                "dividend"
            } else {
                "dividends"
            };
            let badge = format!(
                "estimated · {events_applied} {plural} reinvested since last upload ({})",
                baseline_as_of.format("%Y-%m-%d")
            );
            (true, Some(badge))
        }
    }
}

/// Render a [`PricedPosition`](budget_domain::portfolio::PricedPosition) to a
/// [`PricedPositionDto`].
///
/// `pct_of_portfolio` is `market_value / total_invested` as a PERCENT (ratio ×
/// 100) rounded to 1 dp; `None` when the position is unresolved or
/// `total_invested` is zero. `is_stale` is true when the quote is absent or older
/// than [`STALE_AFTER_HOURS`]. `shares_estimated`/`estimated_badge` carry the
/// DRIP-provenance label so nothing estimated renders as confirmed
/// (`BUDGET-AI-1`).
#[cfg(feature = "server")]
#[must_use]
fn priced_position_to_dto(
    pp: &budget_domain::portfolio::PricedPosition,
    total_invested: budget_domain::money::Money,
    now: chrono::DateTime<chrono::Utc>,
    trailing_divs: &std::collections::BTreeMap<String, rust_decimal::Decimal>,
) -> PricedPositionDto {
    use rust_decimal::Decimal;

    let pct_of_portfolio = match (pp.market_value, total_invested.as_decimal().is_zero()) {
        (Some(mv), false) => {
            let pct = (mv.as_decimal() / total_invested.as_decimal()) * Decimal::from(100);
            Some(pct.round_dp(1).to_string())
        }
        _ => None,
    };

    let is_stale = match &pp.quote {
        None => true,
        Some(q) => (now - q.as_of).num_hours() >= STALE_AFTER_HOURS,
    };

    let (shares_estimated, estimated_badge) = share_provenance_to_badge(&pp.share_provenance);

    let cost_basis_dec = pp.position.cost_basis.map(|m| m.as_decimal());
    let (unrealized_gain_loss, unrealized_gain_loss_pct) =
        match (pp.market_value.map(|m| m.as_decimal()), cost_basis_dec) {
            (Some(mv), Some(cb)) => {
                let gain = (mv - cb).round_dp(2);
                let pct = if cb > Decimal::ZERO {
                    Some(((gain / cb) * Decimal::from(100)).round_dp(2).to_string())
                } else {
                    None
                };
                (Some(gain.to_string()), pct)
            }
            _ => (None, None),
        };

    let daily_change = pp.quote.as_ref().and_then(|q| q.daily_change).map(|d| {
        (d.as_decimal() * pp.position.shares)
            .round_dp(2)
            .to_string()
    });
    let daily_change_pct = pp
        .quote
        .as_ref()
        .and_then(|q| q.daily_change_pct)
        .map(|dp| dp.round_dp(2).to_string());

    let annual_div_dec = trailing_divs
        .get(pp.position.ticker.as_str())
        .copied()
        .filter(|d| *d > Decimal::ZERO);
    let annual_div_per_share = annual_div_dec.map(|d| d.round_dp(4).normalize().to_string());
    let current_yield_pct = match (
        annual_div_dec,
        pp.quote.as_ref().map(|q| q.price.as_decimal()),
    ) {
        (Some(div), Some(price)) if price > Decimal::ZERO => {
            Some(((div / price) * Decimal::from(100)).round_dp(2).to_string())
        }
        _ => None,
    };

    PricedPositionDto {
        ticker: pp.position.ticker.as_str().to_owned(),
        account_label: pp.position.account_label.clone(),
        account_type: account_type_to_string(pp.position.account_type).to_owned(),
        shares: pp.position.shares.to_string(),
        price: pp.quote.as_ref().map(|q| q.price.as_decimal().to_string()),
        provenance: pp
            .quote
            .as_ref()
            .map(|q| provenance_to_string(&q.provenance)),
        as_of: pp.quote.as_ref().map(|q| q.as_of.to_rfc3339()),
        market_value: pp.market_value.map(|m| m.as_decimal().to_string()),
        pct_of_portfolio,
        is_stale,
        shares_estimated,
        estimated_badge,
        cost_basis: cost_basis_dec.map(|d| d.round_dp(2).to_string()),
        unrealized_gain_loss,
        unrealized_gain_loss_pct,
        daily_change,
        daily_change_pct,
        annual_div_per_share,
        current_yield_pct,
        drip_enabled: pp.position.drip_enabled,
    }
}

/// Roll up per-holding metrics and cash balances into one [`AccountSummaryRowDto`]
/// per account using exact `Decimal` arithmetic (`BUDGET-MONEY-1`).
#[must_use]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub fn compute_account_summaries(
    positions: &[PricedPositionDto],
    cash_balances: &[CashBalanceDto],
) -> Vec<AccountSummaryRowDto> {
    use rust_decimal::Decimal;
    use std::collections::BTreeMap;
    use std::str::FromStr;

    // Independent accumulator flags, not a state machine.
    #[allow(clippy::struct_excessive_bools)]
    struct Acc {
        account_type: String,
        holding_count: usize,
        holdings_mv: Decimal,
        cash: Option<Decimal>,
        today_change: Decimal,
        has_today_change: bool,
        /// Sum of recorded cost basis across ALL holdings (including unpriced).
        total_cost_basis: Decimal,
        has_total_cost_basis: bool,
        /// Sum of market value and cost basis ONLY for holdings that have BOTH
        /// a live market value AND a recorded cost basis — prevents unpriced
        /// holdings (e.g. 401(k) CITs) from showing a bogus -100% loss.
        priced_cost_basis_mv: Decimal,
        priced_cost_basis: Decimal,
        has_priced_cost_basis: bool,
        est_annual_div: Decimal,
        has_div: bool,
        has_proxy_price: bool,
        has_est_shares: bool,
    }

    let mut map: BTreeMap<String, Acc> = BTreeMap::new();

    for p in positions {
        let entry = map.entry(p.account_label.clone()).or_insert_with(|| Acc {
            account_type: p.account_type.clone(),
            holding_count: 0,
            holdings_mv: Decimal::ZERO,
            cash: None,
            today_change: Decimal::ZERO,
            has_today_change: false,
            total_cost_basis: Decimal::ZERO,
            has_total_cost_basis: false,
            priced_cost_basis_mv: Decimal::ZERO,
            priced_cost_basis: Decimal::ZERO,
            has_priced_cost_basis: false,
            est_annual_div: Decimal::ZERO,
            has_div: false,
            has_proxy_price: false,
            has_est_shares: false,
        });
        entry.holding_count += 1;
        if p.shares_estimated {
            entry.has_est_shares = true;
        }
        if matches!(
            p.provenance.as_deref(),
            Some("market:sp500_proxy" | "manual")
        ) {
            entry.has_proxy_price = true;
        }
        let mv = p
            .market_value
            .as_deref()
            .and_then(|s| Decimal::from_str(s).ok());
        if let Some(m) = mv {
            entry.holdings_mv += m;
        }
        if let Some(dc) = p
            .daily_change
            .as_deref()
            .and_then(|s| Decimal::from_str(s).ok())
        {
            entry.today_change += dc;
            entry.has_today_change = true;
        }
        if let Some(cb) = p
            .cost_basis
            .as_deref()
            .and_then(|s| Decimal::from_str(s).ok())
        {
            entry.total_cost_basis += cb;
            entry.has_total_cost_basis = true;
            if let Some(m) = mv {
                entry.priced_cost_basis_mv += m;
                entry.priced_cost_basis += cb;
                entry.has_priced_cost_basis = true;
            }
        }
        if let (Some(div), Some(sh)) = (
            p.annual_div_per_share
                .as_deref()
                .and_then(|s| Decimal::from_str(s).ok()),
            Decimal::from_str(p.shares.trim()).ok(),
        ) {
            entry.est_annual_div += (div * sh).round_dp(2);
            entry.has_div = true;
        }
    }

    for c in cash_balances {
        let bal = Decimal::from_str(c.balance.trim()).unwrap_or(Decimal::ZERO);
        let entry = map.entry(c.account_label.clone()).or_insert_with(|| Acc {
            account_type: if c.reserved {
                "reserved cash".to_owned()
            } else {
                "cash".to_owned()
            },
            holding_count: 0,
            holdings_mv: Decimal::ZERO,
            cash: None,
            today_change: Decimal::ZERO,
            has_today_change: false,
            total_cost_basis: Decimal::ZERO,
            has_total_cost_basis: false,
            priced_cost_basis_mv: Decimal::ZERO,
            priced_cost_basis: Decimal::ZERO,
            has_priced_cost_basis: false,
            est_annual_div: Decimal::ZERO,
            has_div: false,
            has_proxy_price: false,
            has_est_shares: false,
        });
        *entry.cash.get_or_insert(Decimal::ZERO) += bal;
    }

    map.into_iter()
        .map(|(account_label, acc)| {
            let cash_dec = acc.cash.unwrap_or(Decimal::ZERO);
            let total_mv = (acc.holdings_mv + cash_dec).round_dp(2);

            let (today_change, today_change_pct) = if acc.has_today_change {
                let dc = acc.today_change.round_dp(2);
                let prior = acc.holdings_mv - dc;
                let pct = if prior > Decimal::ZERO {
                    Some(((dc / prior) * Decimal::from(100)).round_dp(2).to_string())
                } else {
                    None
                };
                (Some(dc.to_string()), pct)
            } else {
                (None, None)
            };

            let adjusted_cost = acc
                .has_total_cost_basis
                .then(|| acc.total_cost_basis.round_dp(2).to_string());
            let (unrealized_gain_loss, unrealized_gain_loss_pct) = if acc.has_priced_cost_basis {
                let cb = acc.priced_cost_basis.round_dp(2);
                let gain = (acc.priced_cost_basis_mv - cb).round_dp(2);
                let pct = if cb > Decimal::ZERO {
                    Some(((gain / cb) * Decimal::from(100)).round_dp(2).to_string())
                } else {
                    None
                };
                (Some(gain.to_string()), pct)
            } else {
                (None, None)
            };

            let (est_annual_div, current_yield_pct) = if acc.has_div {
                let div = acc.est_annual_div.round_dp(2);
                // Only compute yield when holdings have resolved market value
                // (never divide annual stock dividends by cash-only balance).
                let yld = if acc.holdings_mv > Decimal::ZERO {
                    Some(
                        ((div / acc.holdings_mv) * Decimal::from(100))
                            .round_dp(2)
                            .to_string(),
                    )
                } else {
                    None
                };
                (Some(div.to_string()), yld)
            } else {
                (None, None)
            };

            let has_estimates = acc.has_proxy_price || acc.has_est_shares;
            let estimate_reason = match (acc.has_proxy_price, acc.has_est_shares) {
                (true, true) => Some(
                    "Includes S&P 500 proxy pricing and DRIP/payroll share estimates".to_owned(),
                ),
                (true, false) => {
                    Some("Estimated from CSV value scaled by S&P 500 (SPY) swings".to_owned())
                }
                (false, true) => {
                    Some("Includes DRIP / payroll estimated shares since last upload".to_owned())
                }
                (false, false) => None,
            };

            AccountSummaryRowDto {
                account_label,
                account_type: acc.account_type,
                holding_count: acc.holding_count,
                market_value: total_mv.to_string(),
                cash_balance: acc.cash.map(|c| c.round_dp(2).to_string()),
                today_change,
                today_change_pct,
                adjusted_cost,
                unrealized_gain_loss,
                unrealized_gain_loss_pct,
                est_annual_div,
                current_yield_pct,
                has_estimates,
                estimate_reason,
                unavailable_cash: None,
                unavailable_reason: None,
            }
        })
        .collect()
}

/// Render a domain [`PortfolioSnapshot`](budget_domain::portfolio::PortfolioSnapshot)
/// to a [`PortfolioSnapshotDto`].
#[cfg(feature = "server")]
#[must_use]
pub fn snapshot_to_dto(snap: &budget_domain::portfolio::PortfolioSnapshot) -> PortfolioSnapshotDto {
    snapshot_to_dto_with_dividends(snap, &std::collections::BTreeMap::new())
}

/// Render a domain [`PortfolioSnapshot`] enriched with trailing 12-month
/// per-ticker dividend sums (`dividend_events`) and account-level summaries.
#[cfg(feature = "server")]
#[must_use]
pub fn snapshot_to_dto_with_dividends(
    snap: &budget_domain::portfolio::PortfolioSnapshot,
    trailing_divs: &std::collections::BTreeMap<String, rust_decimal::Decimal>,
) -> PortfolioSnapshotDto {
    let positions: Vec<PricedPositionDto> = snap
        .positions
        .iter()
        .map(|pp| priced_position_to_dto(pp, snap.total_invested, snap.captured_at, trailing_divs))
        .collect();
    let cash_balances: Vec<CashBalanceDto> = snap
        .cash_balances
        .iter()
        .map(|b| cash_balance_to_dto(None, b))
        .collect();
    let account_summaries = compute_account_summaries(&positions, &cash_balances);

    PortfolioSnapshotDto {
        positions,
        cash_balances,
        buffer_total: snap.buffer_total.as_decimal().to_string(),
        net_worth: NetWorthDto {
            total_cash: snap.net_worth.total_cash.as_decimal().to_string(),
            total_positions: snap.net_worth.total_positions.as_decimal().to_string(),
            liabilities: snap.net_worth.liabilities.as_decimal().to_string(),
            total: snap.net_worth.total.as_decimal().to_string(),
            unpaid_committed: None,
            held_owed: None,
            untriaged_inflows: None,
        },
        total_invested: snap.total_invested.as_decimal().to_string(),
        account_summaries,
        captured_at: snap.captured_at.to_rfc3339(),
    }
}

// ---------------------------------------------------------------------------
// review_run domain -> DTO (Phase 6) — RUST-DIOXUS-10 boundary
// ---------------------------------------------------------------------------
//
// The single boundary where the audit `ReviewRun` becomes the client-facing
// `ReviewResultDto`. Raw `ClaimSubject` discriminants and raw `UnverifiedReason`
// codes NEVER cross to the client — they are rendered to HUMAN strings HERE
// (`RUST-DIOXUS-10`, `ARCH-API-DTOS-1`). Lives in `budget-ui` (not
// `budget-mappers`) because the DTO is WASM-clean and `budget-mappers` depends on
// `sea-orm`; this mirrors the documented Phase-2 judgment call for the position /
// cash DTO mappers above.

/// Render a [`ClaimSubject`](budget_domain::portfolio::ClaimSubject) to its human
/// display string (`subject_to_display`, `RUST-DIOXUS-10`). The raw discriminant
/// never crosses to the client.
#[cfg(feature = "server")]
#[must_use]
fn subject_to_display(subject: &budget_domain::portfolio::ClaimSubject) -> String {
    use budget_domain::portfolio::ClaimSubject;
    match subject {
        ClaimSubject::Position { ticker } => format!("{ticker} market value"),
        ClaimSubject::Buffer => "Reserved cash buffer".to_owned(),
        ClaimSubject::NetWorth => "Total net worth".to_owned(),
        ClaimSubject::CostBasisGain { ticker } => format!("{ticker} unrealized gain"),
    }
}

/// Render a [`Confidence`](budget_domain::portfolio::Confidence) to its display
/// string (`confidence_to_display`). Display-only — never reconciled.
#[cfg(feature = "server")]
#[must_use]
fn confidence_to_display(confidence: &budget_domain::portfolio::Confidence) -> String {
    use budget_domain::portfolio::Confidence;
    match confidence {
        Confidence::High => "high".to_owned(),
        Confidence::Medium => "medium".to_owned(),
        Confidence::Low => "low".to_owned(),
    }
}

/// Render an [`UnverifiedReason`](budget_domain::portfolio::UnverifiedReason) to a
/// HUMAN string (`unverified_reason_to_string`, `RUST-DIOXUS-10`). Raw codes never
/// reach the client. Money/ratio figures render through their decimal string.
#[cfg(feature = "server")]
#[must_use]
fn unverified_reason_to_string(reason: &budget_domain::portfolio::UnverifiedReason) -> String {
    use budget_domain::portfolio::UnverifiedReason;
    match reason {
        UnverifiedReason::UnknownTicker(t) => {
            format!("cites {t}, which is not in your portfolio")
        }
        UnverifiedReason::ValueMismatch {
            cited,
            ground_truth,
        } => format!(
            "cited {} but your data shows {}",
            cited.as_decimal(),
            ground_truth.as_decimal()
        ),
        UnverifiedReason::MissingMarketData(t) => {
            format!("no current price for {t}, so this figure could not be checked")
        }
        UnverifiedReason::PercentageMismatch {
            cited,
            ground_truth,
        } => format!(
            "cited {}% of portfolio but your data shows {}%",
            cited * rust_decimal::Decimal::from(100),
            ground_truth * rust_decimal::Decimal::from(100)
        ),
        UnverifiedReason::MalformedClaim(detail) => {
            format!("the claim was malformed: {detail}")
        }
    }
}

/// Render a [`ValidationOutcome`](budget_domain::portfolio::ValidationOutcome) to
/// a [`ValidationBadgeDto`] (`outcome_to_badge`). The unverified reason is
/// human-rendered at this boundary.
#[cfg(feature = "server")]
#[must_use]
fn outcome_to_badge(outcome: &budget_domain::portfolio::ValidationOutcome) -> ValidationBadgeDto {
    use budget_domain::portfolio::ValidationOutcome;
    match outcome {
        ValidationOutcome::Verified => ValidationBadgeDto::Verified,
        ValidationOutcome::Unverified(reason) => ValidationBadgeDto::Unverified {
            reason: unverified_reason_to_string(reason),
        },
    }
}

/// Map the domain [`ReviewTerminalState`](budget_domain::portfolio::ReviewTerminalState)
/// to its DTO (`terminal_state_to_dto`).
#[cfg(feature = "server")]
#[must_use]
fn terminal_state_to_dto(
    state: &budget_domain::portfolio::ReviewTerminalState,
) -> ReviewTerminalStateDto {
    use budget_domain::portfolio::ReviewTerminalState;
    match state {
        ReviewTerminalState::Completed => ReviewTerminalStateDto::Completed,
        ReviewTerminalState::NoVerifiableInsights => ReviewTerminalStateDto::NoVerifiableInsights,
        ReviewTerminalState::EmptyPortfolio => ReviewTerminalStateDto::EmptyPortfolio,
        ReviewTerminalState::MalformedOutput => ReviewTerminalStateDto::MalformedOutput,
    }
}

/// Compute the deterministic tax note (N2) for a recommendation, from the
/// `account_type` of the positions its claims cite — NEVER from model output.
///
/// Interpretation of N2 (judgment call, documented): with the available
/// [`AccountType`](budget_domain::enums::AccountType) enum (no Roth/IRA variant),
/// the tax-relevant case is a claim about a holding in an `Investment` account:
/// trimming/selling there has capital-gains implications. A recommendation citing
/// at least one `Position` / `CostBasisGain` claim whose underlying position is in
/// an `Investment` account gets the note; everything else gets `None`. Looked up
/// against the persisted snapshot's positions (the same ground truth reconcile
/// used), so it is fully deterministic and never trusts the model.
#[cfg(feature = "server")]
#[must_use]
fn compute_tax_note(
    rec: &budget_domain::portfolio::Recommendation,
    snapshot: &budget_domain::portfolio::PortfolioSnapshot,
) -> Option<String> {
    use budget_domain::enums::AccountType;
    use budget_domain::portfolio::ClaimSubject;

    let cites_investment_holding = rec.claims.iter().any(|claim| {
        let ticker = match &claim.subject {
            ClaimSubject::Position { ticker } | ClaimSubject::CostBasisGain { ticker } => ticker,
            ClaimSubject::Buffer | ClaimSubject::NetWorth => return false,
        };
        snapshot.positions.iter().any(|pp| {
            pp.position.ticker == *ticker
                && matches!(pp.position.account_type, AccountType::Investment)
        })
    });
    cites_investment_holding.then(|| {
        "This recommendation touches a holding in a taxable investment account; \
         selling or trimming may realize a capital gain or loss. Consider the tax \
         impact and consult a professional."
            .to_owned()
    })
}

/// Render one recommendation + its outcome to a [`RecommendationDto`].
///
/// `outcome` is the recommendation's aggregate (worst-across-claims) outcome,
/// driving the card badge. Each claim is re-reconciled against the snapshot for
/// its own per-claim badge (the use-case persisted only the aggregate outcome per
/// rec; the per-claim breakdown is recomputed deterministically here against the
/// same persisted snapshot — never trusting the model).
#[cfg(feature = "server")]
#[must_use]
fn recommendation_to_dto(
    rec: &budget_domain::portfolio::Recommendation,
    aggregate_outcome: &budget_domain::portfolio::ValidationOutcome,
    snapshot: &budget_domain::portfolio::PortfolioSnapshot,
) -> RecommendationDto {
    let per_claim = budget_app_services::reconcile(rec, snapshot).per_claim;
    let claims = rec
        .claims
        .iter()
        .zip(per_claim.iter())
        .map(|(claim, (_subject, outcome))| ClaimDto {
            subject: subject_to_display(&claim.subject),
            cited_value: claim.cited_value.as_decimal().to_string(),
            cited_percentage: claim.cited_percentage.map(|p| p.to_string()),
            badge: outcome_to_badge(outcome),
        })
        .collect();

    RecommendationDto {
        title: fill_figures(&rec.title, snapshot.goals.as_ref()),
        rationale: fill_figures(&rec.rationale, snapshot.goals.as_ref()),
        confidence: confidence_to_display(&rec.confidence),
        badge: outcome_to_badge(aggregate_outcome),
        claims,
        tax_note: compute_tax_note(rec, snapshot),
    }
}

/// Replace each `[fig:ID]` in review text with the app's own rounded value
/// (stage 4): the model names a figure, the app supplies the number, so a
/// projection can never be misquoted. An id the app did not compute is shown
/// as "[figure not found]"; the card is already marked unverified by
/// `reconcile`.
#[cfg(feature = "server")]
#[must_use]
fn fill_figures(text: &str, goals: Option<&budget_domain::review_goals::ReviewGoals>) -> String {
    use budget_domain::review_goals::{TextPart, split_figure_tags};
    split_figure_tags(text)
        .into_iter()
        .map(|part| match part {
            TextPart::Text(t) => t.to_owned(),
            TextPart::Figure(id) => goals.and_then(|g| g.figure(id)).map_or_else(
                || "[figure not found]".to_owned(),
                budget_domain::review_goals::ReviewFigure::display,
            ),
        })
        .collect()
}

/// Map a persisted [`ReviewRun`](budget_domain::portfolio::ReviewRun) to the
/// client-facing [`ReviewResultDto`] (`review_run_to_dto`, `RUST-DIOXUS-10`).
///
/// Zips `recommendations[i]` with `outcomes` by the LOCKED index-paired shape
/// (`§0.4`); renders subjects/reasons/confidence to human strings at this
/// boundary; computes `tax_note` deterministically (N2) from the snapshot, never
/// from model output; always carries the standing [`PORTFOLIO_REVIEW_DISCLAIMER`].
/// `finish_reason` is audit-only and is NOT surfaced.
#[cfg(feature = "server")]
#[must_use]
pub fn review_run_to_dto(run: &budget_domain::portfolio::ReviewRun) -> ReviewResultDto {
    use budget_domain::portfolio::ValidationOutcome;

    // Index the outcomes by their paired index for an O(1) per-rec lookup.
    let recommendations = run
        .recommendations
        .iter()
        .enumerate()
        .map(|(i, rec)| {
            let aggregate = run
                .outcomes
                .iter()
                .find(|(idx, _)| *idx == i)
                .map_or(&ValidationOutcome::Verified, |(_, o)| o);
            recommendation_to_dto(rec, aggregate, &run.snapshot)
        })
        .collect();

    ReviewResultDto {
        run_id: run.id.value(),
        terminal_state: terminal_state_to_dto(&run.terminal_state),
        recommendations,
        disclaimer: PORTFOLIO_REVIEW_DISCLAIMER,
        news: run
            .snapshot
            .news
            .iter()
            .map(|n| ReviewNewsDto {
                ticker: n.ticker.as_str().to_owned(),
                id: n.id.clone(),
                headline: n.headline.clone(),
                source: n.source.clone(),
                url: n.url.clone(),
                published_at: n.published_at.to_rfc3339(),
            })
            .collect(),
        market_news: run
            .snapshot
            .market_news
            .iter()
            .map(|h| ReviewNewsDto {
                ticker: String::new(),
                id: h.id.clone(),
                headline: h.headline.clone(),
                source: h.source.clone(),
                url: h.url.clone(),
                published_at: h.published_at.to_rfc3339(),
            })
            .collect(),
        web_research: None,
        web_research_note: None,
        model_id: run.model_id.clone(),
        fallback_note: None,
        from_label: None,
    }
}

/// A move of at least this many percent today is worth explaining.
#[cfg(feature = "server")]
const NOTABLE_MOVE_PCT: i64 = 1;

/// The holdings that moved notably today (live market quote, |change| >= 1%)
/// and got no headline: what Google Search research is asked about. Biggest
/// moves first, one entry per ticker, at most
/// [`budget_infrastructure::MAX_RESEARCHED_MOVES`].
#[cfg(feature = "server")]
#[must_use]
pub(crate) fn unexplained_moves(
    snapshot: &budget_domain::portfolio::PortfolioSnapshot,
) -> Vec<budget_infrastructure::HoldingMove> {
    use budget_domain::portfolio::PriceProvenance;
    use rust_decimal::Decimal;

    let mut moves: Vec<(String, Decimal)> = Vec::new();
    for pp in &snapshot.positions {
        let ticker = pp.position.ticker.as_str();
        let Some(q) = pp.quote.as_ref() else { continue };
        let live = matches!(&q.provenance,
            PriceProvenance::Market { source } if source != "plaid"
                && source != budget_domain::account_snapshot::SP500_PROXY_SOURCE);
        let Some(pct) = q.daily_change_pct else {
            continue;
        };
        if !live
            || pct.abs() < Decimal::from(NOTABLE_MOVE_PCT)
            || snapshot.news.iter().any(|n| n.ticker.as_str() == ticker)
            || moves.iter().any(|(t, _)| t == ticker)
        {
            continue;
        }
        moves.push((ticker.to_owned(), pct));
    }
    moves.sort_by(|a, b| b.1.abs().cmp(&a.1.abs()).then(a.0.cmp(&b.0)));
    moves
        .into_iter()
        .take(budget_infrastructure::MAX_RESEARCHED_MOVES)
        .map(|(ticker, pct)| budget_infrastructure::HoldingMove {
            ticker,
            change_pct: pct.round_dp(2).to_string(),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// AI model-id allow-list config (Zach's locked decision #1)
// ---------------------------------------------------------------------------

/// The seeded default model-id allow-list when `GEMINI_MODEL_IDS` is unset
/// (Zach's locked decision #1). This is the ONLY place a model id appears as a
/// literal, and only as the seeded-default config string (`ORCH-TRAINING-CUTOFF-1`).
#[cfg(feature = "server")]
const DEFAULT_GEMINI_MODEL_IDS: &str = "gemini-4-hydrogen,gemini-3.8-flash,gemini-3.5-flash-lite";

/// Parse a comma-separated model-id list: trims blanks, drops empties, dedups
/// while keeping first occurrence + order. Pure (no env) so it is unit-tested
/// directly (the env mutation needed to test [`allowed_model_ids`] is forbidden
/// here — `unsafe-code` is denied in this crate).
#[cfg(feature = "server")]
#[must_use]
fn parse_model_ids(raw: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|s| seen.insert(s.to_string()))
        .map(ToOwned::to_owned)
        .collect()
}

/// The configured model-id list from `GEMINI_MODEL_IDS` (comma-separated),
/// falling back to the seeded default: Pro, Flash, Lite by position.
#[cfg(feature = "server")]
#[must_use]
pub fn configured_model_ids() -> Vec<String> {
    let raw =
        std::env::var("GEMINI_MODEL_IDS").unwrap_or_else(|_| DEFAULT_GEMINI_MODEL_IDS.to_owned());
    parse_model_ids(&raw)
}

/// The allow-list every AI feature uses: the configured list with the owner's
/// saved tier picks in their tiers' places (backlog item 29; picks as last
/// read by `model_tiers::server::refresh_picks`).
#[cfg(feature = "server")]
#[must_use]
pub fn allowed_model_ids() -> Vec<String> {
    budget_domain::ai_models::effective_model_ids(
        &configured_model_ids(),
        &crate::services::model_tiers::server::cached_picks(),
    )
}

// ---------------------------------------------------------------------------
// Server-fn error helper
// ---------------------------------------------------------------------------

/// Map a human error string to an opaque HTTP 500 `ServerFnError`.
#[cfg(feature = "server")]
fn internal_error(message: impl Into<String>) -> ServerFnError {
    ServerFnError::ServerError {
        message: message.into(),
        code: 500,
        details: None,
    }
}

// ---------------------------------------------------------------------------
// Server functions (gate FIRST — BUDGET-AUTH-GATE-1; DTOs only — ARCH-API-DTOS-1)
// ---------------------------------------------------------------------------

/// List the authenticated user's positions (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn list_positions() -> Result<Vec<PositionDto>, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    let positions = state
        .position_source
        .positions_for_user(user.id())
        .await
        .map_err(|e| internal_error(e.to_string()))?;
    Ok(positions.iter().map(position_to_dto).collect())
}

/// Add a position for the authenticated user (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 422-shaped 500 on a malformed
/// payload; 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn add_position(input: AddPositionDto) -> Result<PositionDto, ServerFnError> {
    use budget_domain::ids::PositionId;

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    let position = add_position_dto_to_domain(
        PositionId::generate(),
        user.id(),
        &input,
        chrono::Utc::now(),
    )
    .map_err(internal_error)?;

    state
        .position_source
        .insert(&position)
        .await
        .map_err(|e| internal_error(e.to_string()))?;
    Ok(position_to_dto(&position))
}

/// Edit an existing position (`BUDGET-AUTH-GATE-1`). The position's `id` is taken
/// from the path arg; the rest from the form payload. `user_id`-scoped.
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 500 on a malformed payload or
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn edit_position(id: Uuid, input: AddPositionDto) -> Result<PositionDto, ServerFnError> {
    use budget_domain::ids::PositionId;

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    let position =
        add_position_dto_to_domain(PositionId::new(id), user.id(), &input, chrono::Utc::now())
            .map_err(internal_error)?;

    state
        .position_source
        .update(&position)
        .await
        .map_err(|e| internal_error(e.to_string()))?;
    Ok(position_to_dto(&position))
}

/// Delete a position by id (`BUDGET-AUTH-GATE-1`, `user_id`-scoped per
/// `SPEC §9.1`).
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn delete_position(id: Uuid) -> Result<(), ServerFnError> {
    use budget_domain::ids::PositionId;

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    state
        .position_source
        .delete(user.id(), PositionId::new(id))
        .await
        .map_err(|e| internal_error(e.to_string()))?;
    Ok(())
}

/// Upload (PER-ACCOUNT UPSERT) the holdings for ONE account (`§2.7/§6`,
/// `BUDGET-AUTH-GATE-1`). Reconciles the positions IN THE GIVEN ACCOUNT ONLY in a
/// single transaction (`ARCH-EXPLICIT-TX-1`): re-baseline survivors (preserving
/// `drip_enabled`), remove sold-off holdings (sweep scoped to the account),
/// insert new holdings DRIP-off. **Positions in every other account are left
/// untouched.** Returns the account's positions after the upsert.
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 400 on a malformed payload
/// (bad ticker / shares / `account_type`); 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn upload_account_positions(
    input: AccountUploadDto,
) -> Result<Vec<PositionDto>, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    // Validate the account type + parse every uploaded holding through the domain
    // newtypes at the boundary (ARCH-BOUNDARY-VALIDATION-1). A malformed payload
    // is a typed 400 before any write.
    let account_type =
        account_type_from_string(&input.account_type).map_err(|e| ServerFnError::ServerError {
            message: e,
            code: 400,
            details: None,
        })?;
    let uploaded = input
        .positions
        .iter()
        .map(uploaded_dto_to_domain)
        .collect::<Result<Vec<_>, String>>()
        .map_err(|e| ServerFnError::ServerError {
            message: e,
            code: 400,
            details: None,
        })?;

    let clean_account_label =
        crate::services::portfolio_csv::sanitize_account_label(&input.account_label);
    if clean_account_label.is_empty() {
        return Err(ServerFnError::ServerError {
            message: "account_label must not be empty".to_owned(),
            code: 400,
            details: None,
        });
    }

    if crate::services::portfolio_payroll::effective_api_managed_labels(
        state.settings_db.as_deref(),
        user.id(),
    )
    .await
    .map_err(internal_error)?
    .contains(&clean_account_label)
    {
        return Err(ServerFnError::ServerError {
            message: crate::services::portfolio_payroll::plaid_owned_account_message(
                &clean_account_label,
            ),
            code: 409,
            details: None,
        });
    }

    state
        .position_source
        .upsert_account(
            user.id(),
            &clean_account_label,
            account_type,
            &uploaded,
            chrono::Utc::now(),
        )
        .await
        .map_err(|e| internal_error(e.to_string()))?;

    // Baseline upload invariant: bump `last_applied_paycheck_date` to today so
    // past paychecks already reflected in this CSV are never re-applied, and
    // persist any CSV-derived unit prices (+ SPY benchmark) for unpriced holdings.
    if let Some(db) = state.settings_db.as_deref() {
        crate::services::portfolio_payroll::mark_account_baseline_synced(
            db,
            user.id(),
            &clean_account_label,
            chrono::Utc::now().date_naive(),
        )
        .await;
        save_position_fallback_prices(
            db,
            state.market.as_ref(),
            user.id(),
            &clean_account_label,
            &input.positions,
        )
        .await;
    }

    // Return the freshly-reconciled positions (the whole portfolio; the UI groups
    // by account). user_id-scoped (SPEC §9.1).
    let positions = state
        .position_source
        .positions_for_user(user.id())
        .await
        .map_err(|e| internal_error(e.to_string()))?;
    Ok(positions.iter().map(position_to_dto).collect())
}

/// Outcome of scanning the local portfolio brokerage CSV drop-folder
/// (`PORTFOLIO_CSV_DIR`, default `./imports/portfolio/`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortfolioCsvScanDto {
    /// Directory scanned for brokerage CSVs.
    pub folder: String,
    /// Number of CSV files successfully parsed, upserted, and archived.
    pub files_processed: u32,
    /// Distinct account labels reconciled during the scan.
    pub accounts_updated: Vec<String>,
    /// Total holdings currently persisted across the user's portfolio.
    pub total_positions: u32,
    /// Any per-file or per-row errors encountered.
    pub errors: Vec<String>,
}

/// Toggle DRIP for ALL holdings in one account (`BUDGET-AUTH-GATE-1`).
///
/// Updates every position in `(user.id(), account_label)` in place; returns the
/// number of positions updated.
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn set_account_drip_enabled(
    account_label: String,
    enabled: bool,
) -> Result<u32, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    let target = account_label.trim();
    if target.is_empty() {
        return Err(internal_error("account_label must not be empty"));
    }

    let positions = state
        .position_source
        .positions_for_user(user.id())
        .await
        .map_err(|e| internal_error(e.to_string()))?;

    let targets: Vec<_> = positions
        .into_iter()
        .filter(|p| p.account_label == target)
        .collect();
    let updated = targets.len();
    let futs = targets.into_iter().map(|pos| {
        state
            .position_source
            .set_drip_enabled(user.id(), pos.id, enabled)
    });
    futures::future::try_join_all(futs)
        .await
        .map_err(|e| internal_error(e.to_string()))?;

    Ok(u32::try_from(updated).unwrap_or(u32::MAX))
}

/// Scan the local portfolio brokerage CSV drop-folder (`PORTFOLIO_CSV_DIR`,
/// default `./imports/portfolio/`), parse Fidelity/Vanguard/Schwab/simple CSVs
/// (automatically splitting multi-account exports by `Account Name` or using
/// the filename stem as account label), upsert each account independently while
/// preserving existing DRIP flags, and archive processed files to
/// `<folder>/processed/` (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 500 on I/O or persistence failure.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn scan_portfolio_csv_folder() -> Result<PortfolioCsvScanDto, ServerFnError> {
    use std::path::PathBuf;

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;
    use crate::services::portfolio_csv::parse_brokerage_csv;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    let folder_str =
        std::env::var("PORTFOLIO_CSV_DIR").unwrap_or_else(|_| "./imports/portfolio".to_owned());
    let dir = PathBuf::from(&folder_str);
    std::fs::create_dir_all(&dir)
        .map_err(|e| internal_error(format!("could not create '{folder_str}': {e}")))?;

    let mut csv_files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| internal_error(format!("could not read '{folder_str}': {e}")))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
        })
        .collect();
    csv_files.sort();

    let plaid_owned = crate::services::portfolio_payroll::effective_api_managed_labels(
        state.settings_db.as_deref(),
        user.id(),
    )
    .await
    .map_err(internal_error)?;

    let processed_dir = dir.join("processed");
    let mut files_processed: usize = 0;
    let mut accounts_updated: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for (file_idx, path) in csv_files.into_iter().enumerate() {
        let fallback_label = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Brokerage")
            .replace(['_', '-'], " ");
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                errors.push(format!("{}: read error ({e})", path.display()));
                continue;
            }
        };

        let groups = parse_brokerage_csv(&text, &fallback_label, "investment");
        if groups.is_empty() {
            errors.push(format!("{}: no equity holdings recognized", path.display()));
            continue;
        }

        let mut file_ok = true;
        for group in groups {
            let account_type = account_type_from_string(&group.account_type)
                .unwrap_or(budget_domain::enums::AccountType::Investment);
            let mut domain_positions = Vec::with_capacity(group.positions.len());
            let mut group_valid = true;
            for row in &group.positions {
                match uploaded_dto_to_domain(row) {
                    Ok(p) => domain_positions.push(p),
                    Err(e) => {
                        errors.push(format!("{} ({}): {e}", group.account_label, row.ticker));
                        group_valid = false;
                        file_ok = false;
                    }
                }
            }
            // Never run upsert_account (which sweeps absent tickers) on a
            // partially-failed group, so a malformed row can never delete a holding.
            if !group_valid || domain_positions.is_empty() {
                continue;
            }
            if plaid_owned.contains(&group.account_label) {
                errors.push(
                    crate::services::portfolio_payroll::plaid_owned_account_message(
                        &group.account_label,
                    ),
                );
                continue;
            }
            match state
                .position_source
                .upsert_account(
                    user.id(),
                    &group.account_label,
                    account_type,
                    &domain_positions,
                    chrono::Utc::now(),
                )
                .await
            {
                Ok(()) => {
                    if let Some(db) = state.settings_db.as_deref() {
                        crate::services::portfolio_payroll::mark_account_baseline_synced(
                            db,
                            user.id(),
                            &group.account_label,
                            chrono::Utc::now().date_naive(),
                        )
                        .await;
                    }
                    if !accounts_updated.contains(&group.account_label) {
                        accounts_updated.push(group.account_label);
                    }
                }
                Err(e) => {
                    errors.push(format!("{}: upsert failed ({e})", group.account_label));
                    file_ok = false;
                }
            }
        }

        if file_ok {
            if let Err(e) = std::fs::create_dir_all(&processed_dir) {
                errors.push(format!("create processed dir failed: {e}"));
                continue;
            }
            // Archive with a sanitized filename + scrubbed CSV body.
            let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
            let dest = processed_dir.join(format!("{ts}_portfolio_{file_idx}.csv"));
            let scrubbed = budget_app_services::sanitize_csv_for_archive(&text);
            if let Err(e) =
                std::fs::write(&dest, scrubbed).and_then(|()| std::fs::remove_file(&path))
            {
                errors.push(format!("{}: archive failed ({e})", path.display()));
            } else {
                files_processed += 1;
            }
        }
    }

    let total = state
        .position_source
        .positions_for_user(user.id())
        .await
        .map_or(0, |v| v.len());

    Ok(PortfolioCsvScanDto {
        folder: folder_str,
        files_processed: u32::try_from(files_processed).unwrap_or(u32::MAX),
        accounts_updated,
        total_positions: u32::try_from(total).unwrap_or(u32::MAX),
        errors,
    })
}

/// Toggle a position's DRIP flag inline (`§2.7`, `BUDGET-AUTH-GATE-1`). A targeted
/// single-column update that PERSISTS and SURVIVES uploads (it is per-position
/// config, never a re-baseline). `user_id`-scoped (`SPEC §9.1`).
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn set_drip_enabled(id: Uuid, enabled: bool) -> Result<(), ServerFnError> {
    use budget_domain::ids::PositionId;

    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    state
        .position_source
        .set_drip_enabled(user.id(), PositionId::new(id), enabled)
        .await
        .map_err(|e| internal_error(e.to_string()))?;
    Ok(())
}

/// List the authenticated user's cash balances (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn list_cash_balances() -> Result<Vec<CashBalanceDto>, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    let balances = state
        .balance_source
        .balances_for_user(user.id())
        .await
        .map_err(|e| internal_error(e.to_string()))?;
    // The domain CashBalance is id-free; the table view keys off account_label,
    // so id is surfaced as None on the read path (the upsert resolves it by the
    // natural key server-side).
    Ok(balances
        .iter()
        .map(|b| cash_balance_to_dto(None, b))
        .collect())
}

/// Insert or update a cash balance, keyed by account label (`BUDGET-AUTH-GATE-1`).
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 500 on a malformed payload or
/// persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn upsert_cash_balance(input: CashBalanceDto) -> Result<CashBalanceDto, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    let balance = cash_balance_dto_to_domain(&input).map_err(internal_error)?;
    state
        .balance_source
        .upsert(user.id(), &balance)
        .await
        .map_err(|e| internal_error(e.to_string()))?;
    Ok(cash_balance_to_dto(input.id, &balance))
}

/// Assemble the grounding snapshot for the authenticated user (`§Phase 3`,
/// `§Phase 7.4`): load positions + balances concurrently, FIRST run the lazy
/// idempotent DRIP catch-up engine per position (apply any new dividends once
/// each, `BUDGET-IDEMPOTENT-MONTH-INIT-1`), then fan out market quotes via
/// `try_join_all` (`ARCH-PARALLEL-INDEPENDENT-1`) and assemble the snapshot. The
/// priced rows carry the estimated current shares + each position's
/// [`ShareProvenance`](budget_domain::portfolio::ShareProvenance) label so nothing
/// estimated renders as confirmed (`BUDGET-AI-1`).
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 500 on persistence/market/DRIP
/// failure.
#[allow(clippy::unused_async)]
#[server]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub async fn portfolio_snapshot() -> Result<PortfolioSnapshotDto, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;

    // Independent reads: positions + balances concurrently
    // (`ARCH-PARALLEL-INDEPENDENT-1`).
    let (positions, balances) = tokio::try_join!(
        state.position_source.positions_for_user(user.id()),
        state.balance_source.balances_for_user(user.id()),
    )
    .map_err(|e| internal_error(e.to_string()))?;

    let now = chrono::Utc::now();
    let tickers: Vec<budget_domain::portfolio::Ticker> =
        positions.iter().map(|p| p.ticker.clone()).collect();

    // Keep the server-side Finnhub WebSocket subscribed to every holding ticker
    // (+ SPY for S&P 500 proxy scaling of unpriced holdings).
    let ticker_strs: Vec<String> = tickers.iter().map(|t| t.as_str().to_owned()).collect();
    state.live_quotes.ensure_subscribed(&ticker_strs);

    // Backfill trailing-12-month dividends (24h cached per ticker) in the
    // background so 1-second live quote ticks never block on external
    // Tiingo/Yahoo HTTP calls (`SPIRIT-OPTIMIZE-1`).
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        static BACKFILL_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        if BACKFILL_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let drip = std::sync::Arc::clone(&state.drip);
            let bg_tickers = tickers.clone();
            tokio::spawn(async move {
                drip.ensure_trailing_12m_dividends(&bg_tickers, now).await;
                BACKFILL_IN_FLIGHT.store(false, Ordering::Release);
            });
        }
    }

    let mut snapshot = budget_app_services::assemble_snapshot_with_drip(
        user.id(),
        positions,
        balances,
        state.market.as_ref(),
        state.drip.as_ref(),
        now,
    )
    .await
    .map_err(|e| internal_error(e.to_string()))?;

    // Overlay any fresher live Finnhub WebSocket trade ticks onto resolved quotes
    // and apply generalized CSV fallback + S&P 500 (`SPY`) proxy estimation for
    // any holding with no live market quote (e.g. workplace 401(k) CIT funds).
    let fallback_prices = if let Some(db) = state.settings_db.as_deref() {
        load_position_fallback_prices(db, user.id()).await
    } else {
        std::collections::BTreeMap::new()
    };
    let needs_spy_proxy = snapshot.positions.iter().any(|pp| {
        pp.quote.is_none()
            && fallback_prices.contains_key(&(
                pp.position.account_label.clone(),
                pp.position.ticker.as_str().to_owned(),
            ))
    });
    let spy_quote = if needs_spy_proxy {
        let mut fetched = None;
        if let Ok(spy_ticker) = budget_domain::portfolio::Ticker::try_new("SPY") {
            fetched = state.market.quote(&spy_ticker).await.ok().flatten();
        }
        if let (Some(q), Some(tick)) = (fetched.as_mut(), state.live_quotes.latest_tick("SPY"))
            && tick.as_of >= q.as_of
        {
            apply_live_ws_tick_to_quote(q, tick);
        }
        fetched
    } else {
        None
    };

    let mut mutated_mv = false;
    for pp in &mut snapshot.positions {
        // 1. Live Finnhub WebSocket overlay for market-priced holdings.
        if let Some(q) = pp.quote.as_mut()
            && let Some(tick) = state.live_quotes.latest_tick(pp.position.ticker.as_str())
            && tick.as_of >= q.as_of
        {
            apply_live_ws_tick_to_quote(q, tick);
            let mv = budget_domain::money::Money::from_decimal(
                q.price.as_decimal() * pp.position.shares,
            )
            .round_to_cents();
            pp.market_value = Some(mv);
            mutated_mv = true;
        }
        // 2. Generalized CSV fallback + S&P 500 proxy for unpriced holdings.
        if pp.quote.is_none()
            && let Some(&(manual_unit, bench_base)) = fallback_prices.get(&(
                pp.position.account_label.clone(),
                pp.position.ticker.as_str().to_owned(),
            ))
        {
            // CSV and Plaid alike (owner decision 2026-12-10): the stored unit
            // price is the baseline as of the upload or sync, moved with the
            // S&P 500 since then, so the value follows the market in real time.
            let proxy =
                compute_fallback_proxy_quote(manual_unit, bench_base, spy_quote.as_ref(), now);
            let mv = budget_domain::money::Money::from_decimal(
                proxy.price.as_decimal() * pp.position.shares,
            )
            .round_to_cents();
            pp.quote = Some(proxy);
            pp.market_value = Some(mv);
            mutated_mv = true;
        }
    }

    if mutated_mv {
        let total_positions = snapshot
            .positions
            .iter()
            .filter_map(|pp| pp.market_value)
            .fold(budget_domain::money::Money::ZERO, |acc, m| acc + m);
        snapshot.total_invested = total_positions;
        snapshot.net_worth.total_positions = total_positions;
        snapshot.net_worth.total =
            snapshot.net_worth.total_cash + total_positions - snapshot.net_worth.liabilities;
    }

    // Subtract unpaid committed expenses + positive held money + positive
    // untriaged settled inflows from Net Worth (`liabilities`).
    let breakdown = if let Some(db) = state.settings_db.as_deref() {
        load_unpaid_committed_liabilities(db, user.id()).await
    } else {
        NetWorthLiabilitiesBreakdown::default()
    };
    let total_liabilities = breakdown.total();
    snapshot.net_worth.liabilities = total_liabilities;
    snapshot.net_worth.total =
        snapshot.net_worth.total_cash + snapshot.net_worth.total_positions - total_liabilities;

    // Single aggregate query for trailing 12-month dividends per share
    // (`SPIRIT-OPTIMIZE-1`: zero N+1).
    let trailing_divs = if let Some(db) = state.settings_db.as_deref() {
        load_trailing_12m_dividends(db).await
    } else {
        std::collections::BTreeMap::new()
    };

    // Save today's per-account values, once a day (stage 2 of
    // `docs/PORTFOLIO_REVIEW_REDESIGN.md`). Piggy-backs on this visit rather
    // than a timer, so an idle app lets the database sleep; after the first
    // call of the day it is an in-memory check, and the write itself runs in
    // the background (`RUST-DOMAIN-5`).
    crate::services::retirement_goals::record_daily_account_snapshot(&snapshot).await;

    let mut dto = snapshot_to_dto_with_dividends(&snapshot, &trailing_divs);
    dto.net_worth.unpaid_committed = breakdown
        .unpaid_committed
        .is_positive()
        .then(|| breakdown.unpaid_committed.as_decimal().to_string());
    dto.net_worth.held_owed = breakdown
        .held_owed
        .is_positive()
        .then(|| breakdown.held_owed.as_decimal().to_string());
    dto.net_worth.untriaged_inflows = breakdown
        .untriaged_inflows
        .is_positive()
        .then(|| breakdown.untriaged_inflows.as_decimal().to_string());
    if let Some(db) = state.settings_db.as_deref() {
        let unavailable_map = load_account_unavailable_cash(db, user.id()).await;
        apply_unavailable_cash_to_summaries(&mut dto.account_summaries, &unavailable_map);
    }
    Ok(dto)
}

#[cfg(feature = "server")]
#[derive(Debug, Clone, Copy)]
struct NetWorthLiabilitiesBreakdown {
    unpaid_committed: budget_domain::money::Money,
    held_owed: budget_domain::money::Money,
    untriaged_inflows: budget_domain::money::Money,
}

#[cfg(feature = "server")]
impl Default for NetWorthLiabilitiesBreakdown {
    fn default() -> Self {
        Self {
            unpaid_committed: budget_domain::money::Money::ZERO,
            held_owed: budget_domain::money::Money::ZERO,
            untriaged_inflows: budget_domain::money::Money::ZERO,
        }
    }
}

#[cfg(feature = "server")]
impl NetWorthLiabilitiesBreakdown {
    fn total(self) -> budget_domain::money::Money {
        self.unpaid_committed + self.held_owed + self.untriaged_inflows
    }
}

#[cfg(feature = "server")]
async fn load_unpaid_committed_liabilities(
    db: &sea_orm::DatabaseConnection,
    user_id: budget_domain::ids::UserId,
) -> NetWorthLiabilitiesBreakdown {
    use budget_domain::money::Money;
    use chrono::Datelike;
    use rust_decimal::Decimal;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    // 1. Current open month's unpaid committed = |Committed| - |Actual (Closed)|
    //    from `get_envelope_summary` (includes Assumed Fixed bills like Rent,
    //    plus all open Pending/Expected charges — matching `/budget` to the penny).
    let today = chrono::Utc::now().date_naive();
    let unpaid_this_month = match crate::services::ledger::get_envelope_summary(
        today.year(),
        i32::try_from(today.month()).unwrap_or(1),
    )
    .await
    {
        Ok(env) => {
            let diff = env.actual_spent.as_decimal() - env.month_expenses.as_decimal();
            if diff > Decimal::ZERO {
                Money::from_decimal(diff).round_to_cents()
            } else {
                Money::ZERO
            }
        }
        Err(_) => Money::ZERO,
    };

    // 2. Remaining unpaid balance on active spread-payment obligations (future months).
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        SELECT COALESCE(SUM(ro.remaining_amount), 0) AS rem
        FROM repayment_obligations ro
        WHERE ro.user_id = $1
          AND ro.status = 'active'
          AND ro.remaining_amount > 0
        ",
        vec![user_id.value().into()],
    );
    let obligations_remaining = match db.query_one(stmt).await {
        Ok(Some(row)) => row
            .try_get::<Decimal>("", "rem")
            .ok()
            .filter(|d| *d > Decimal::ZERO)
            .map_or(Money::ZERO, |d| Money::from_decimal(d).round_to_cents()),
        _ => Money::ZERO,
    };

    // 3. Positive held-money balances (money sitting in your accounts that
    //    belongs to someone else, e.g. a sublet security deposit or tax
    //    reserve) are liabilities and must not inflate Net Worth.
    let held_stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        SELECT COALESCE(SUM(bal), 0) AS held_owed
        FROM (
            SELECT SUM(amount) AS bal
            FROM transactions
            WHERE user_id = $1
              AND held_label IS NOT NULL
            GROUP BY held_label
            HAVING SUM(amount) > 0
        ) sub
        ",
        vec![user_id.value().into()],
    );
    let held_owed_out = match db.query_one(held_stmt).await {
        Ok(Some(row)) => row
            .try_get::<Decimal>("", "held_owed")
            .ok()
            .filter(|d| *d > Decimal::ZERO)
            .map_or(Money::ZERO, |d| Money::from_decimal(d).round_to_cents()),
        _ => Money::ZERO,
    };

    // 4. Positive untriaged settled inflows sitting in bank cash must not
    //    inflate Net Worth before the user classifies them (e.g. income vs.
    //    held security deposit).
    let untriaged_stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        SELECT COALESCE(SUM(t.amount), 0) AS untriaged_in
        FROM transactions t
        WHERE t.user_id = $1
          AND t.status = 'settled'
          AND t.amount > 0
          AND t.category_id IS NULL
          AND t.income_kind IS NULL
          AND t.is_transfer = false
          AND t.is_rollover = false
          AND t.is_carryover_correction = false
          AND t.is_fund_draw = false
        ",
        vec![user_id.value().into()],
    );
    let untriaged_inflows = match db.query_one(untriaged_stmt).await {
        Ok(Some(row)) => row
            .try_get::<Decimal>("", "untriaged_in")
            .ok()
            .filter(|d| *d > Decimal::ZERO)
            .map_or(Money::ZERO, |d| Money::from_decimal(d).round_to_cents()),
        _ => Money::ZERO,
    };

    NetWorthLiabilitiesBreakdown {
        unpaid_committed: unpaid_this_month + obligations_remaining,
        held_owed: held_owed_out,
        untriaged_inflows,
    }
}

/// Per-account inaccessible cash breakdown (all positive exact decimals).
#[cfg(feature = "server")]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct AccountUnavailableCash {
    pending_outflows: rust_decimal::Decimal,
    untriaged_inflows: rust_decimal::Decimal,
    held_owed: rust_decimal::Decimal,
}

#[cfg(feature = "server")]
impl AccountUnavailableCash {
    fn total(&self) -> rust_decimal::Decimal {
        (self.pending_outflows + self.untriaged_inflows + self.held_owed).round_dp(2)
    }

    fn reason(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.pending_outflows > rust_decimal::Decimal::ZERO {
            parts.push(format!(
                "Pending: ${:.2}",
                self.pending_outflows.round_dp(2)
            ));
        }
        if self.untriaged_inflows > rust_decimal::Decimal::ZERO {
            parts.push(format!(
                "Untriaged: ${:.2}",
                self.untriaged_inflows.round_dp(2)
            ));
        }
        if self.held_owed > rust_decimal::Decimal::ZERO {
            parts.push(format!("Held: ${:.2}", self.held_owed.round_dp(2)));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// Pure helper: subtract each cash-only account's inaccessible cash (pending
/// outflows, untriaged settled inflows, positive held money) from its displayed
/// `market_value` and populate `unavailable_cash` + `unavailable_reason`.
#[cfg(feature = "server")]
fn apply_unavailable_cash_to_summaries(
    summaries: &mut [AccountSummaryRowDto],
    by_label: &std::collections::HashMap<String, AccountUnavailableCash>,
) {
    use rust_decimal::Decimal;
    use std::str::FromStr;

    for row in summaries {
        if row.holding_count > 0 {
            continue;
        }
        let Some(unavail) = by_label.get(&row.account_label) else {
            continue;
        };
        let tot = unavail.total();
        if tot <= Decimal::ZERO {
            continue;
        }
        if let Ok(mv) = Decimal::from_str(row.market_value.trim()) {
            let usable = (mv - tot).round_dp(2);
            row.market_value = usable.to_string();
        }
        row.unavailable_cash = Some(tot.to_string());
        row.unavailable_reason = unavail.reason();
    }
}

/// Query per-account inaccessible cash (pending outflows, untriaged settled
/// inflows, positive held money) keyed by `Account::display_label()`.
#[cfg(feature = "server")]
async fn load_account_unavailable_cash(
    db: &sea_orm::DatabaseConnection,
    user_id: budget_domain::ids::UserId,
) -> std::collections::HashMap<String, AccountUnavailableCash> {
    use rust_decimal::Decimal;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    let mut out: std::collections::HashMap<String, AccountUnavailableCash> =
        std::collections::HashMap::new();

    let run_query = |sql: &'static str| async move {
        let stmt =
            Statement::from_sql_and_values(DbBackend::Postgres, sql, vec![user_id.value().into()]);
        db.query_all(stmt)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|row| {
                let inst: Option<String> = row.try_get("", "institution_name").ok().flatten();
                let mask: Option<String> = row.try_get("", "account_mask").ok().flatten();
                let name: String = row.try_get("", "name").ok()?;
                let amt: Decimal = row.try_get("", "amt").ok()?;
                if amt <= Decimal::ZERO {
                    return None;
                }
                let label = budget_domain::account::format_institution_mask_label(
                    inst.as_deref(),
                    mask.as_deref(),
                )
                .unwrap_or(name);
                Some((label, amt.round_dp(2)))
            })
            .collect::<Vec<_>>()
    };

    let (pending, untriaged, held) = tokio::join!(
        run_query(
            r"
            SELECT a.institution_name, a.account_mask, a.name,
                   COALESCE(SUM(ABS(t.amount)), 0) AS amt
            FROM transactions t
            JOIN accounts a ON a.id = t.account_id
            WHERE t.user_id = $1
              AND t.status = 'pending'
              AND t.amount < 0
              AND t.is_transfer = false
              AND t.is_rollover = false
              AND t.is_carryover_correction = false
            GROUP BY a.id, a.institution_name, a.account_mask, a.name
            ",
        ),
        run_query(
            r"
            SELECT a.institution_name, a.account_mask, a.name,
                   COALESCE(SUM(t.amount), 0) AS amt
            FROM transactions t
            JOIN accounts a ON a.id = t.account_id
            WHERE t.user_id = $1
              AND t.status = 'settled'
              AND t.amount > 0
              AND t.category_id IS NULL
              AND t.income_kind IS NULL
              AND t.is_transfer = false
              AND t.is_rollover = false
              AND t.is_carryover_correction = false
              AND t.is_fund_draw = false
            GROUP BY a.id, a.institution_name, a.account_mask, a.name
            ",
        ),
        run_query(
            r"
            SELECT a.institution_name, a.account_mask, a.name,
                   COALESCE(SUM(sub.bal), 0) AS amt
            FROM (
                SELECT t.account_id, t.held_label, SUM(t.amount) AS bal
                FROM transactions t
                WHERE t.user_id = $1
                  AND t.held_label IS NOT NULL
                  AND t.account_id IS NOT NULL
                GROUP BY t.account_id, t.held_label
                HAVING SUM(t.amount) > 0
            ) sub
            JOIN accounts a ON a.id = sub.account_id
            GROUP BY a.id, a.institution_name, a.account_mask, a.name
            ",
        ),
    );

    for (label, amt) in pending {
        out.entry(label).or_default().pending_outflows += amt;
    }
    for (label, amt) in untriaged {
        out.entry(label).or_default().untriaged_inflows += amt;
    }
    for (label, amt) in held {
        out.entry(label).or_default().held_owed += amt;
    }
    out
}

#[cfg(feature = "server")]
fn apply_live_ws_tick_to_quote(
    q: &mut budget_domain::portfolio::PriceQuote,
    tick: crate::finnhub_ws::LiveTick,
) {
    use rust_decimal::Decimal;
    // Preserve previous close from the initial REST quote so Today's Change
    // updates continuously with each live WebSocket trade tick.
    if let Some(old_d) = q.daily_change {
        let prev_close = q.price.as_decimal() - old_d.as_decimal();
        if prev_close > Decimal::ZERO {
            let new_d = tick.price.as_decimal() - prev_close;
            q.daily_change =
                Some(budget_domain::money::Money::from_decimal(new_d).round_to_cents());
            q.daily_change_pct = Some(((new_d / prev_close) * Decimal::from(100)).round_dp(2));
        }
    }
    q.price = tick.price;
    q.as_of = tick.as_of;
}

/// Pure generalized fallback quote for ANY holding whose ticker has no live
/// market quote (e.g. workplace 401(k) CIT funds): uses the CSV-derived unit
/// price scaled by S&P 500 (`SPY`) swings since upload (`BUDGET-MONEY-1`).
#[cfg(feature = "server")]
#[must_use]
pub(crate) fn compute_fallback_proxy_quote(
    manual_unit_price: rust_decimal::Decimal,
    benchmark_base_price: Option<rust_decimal::Decimal>,
    spy_quote: Option<&budget_domain::portfolio::PriceQuote>,
    now: chrono::DateTime<chrono::Utc>,
) -> budget_domain::portfolio::PriceQuote {
    use budget_domain::money::Money;
    use budget_domain::portfolio::{PriceProvenance, PriceQuote};
    use rust_decimal::Decimal;

    if let (Some(base), Some(sq)) = (benchmark_base_price, spy_quote)
        && base > Decimal::ZERO
        && sq.price.as_decimal() > Decimal::ZERO
    {
        let ratio = sq.price.as_decimal() / base;
        let est_price = Money::from_decimal(manual_unit_price * ratio).round_to_cents();
        let daily_change = sq.daily_change_pct.map(|dp| {
            Money::from_decimal(est_price.as_decimal() * dp / Decimal::from(100)).round_to_cents()
        });
        return PriceQuote {
            price: est_price,
            provenance: PriceProvenance::Market {
                source: budget_domain::account_snapshot::SP500_PROXY_SOURCE.to_owned(),
            },
            as_of: sq.as_of,
            daily_change,
            daily_change_pct: sq.daily_change_pct,
        };
    }

    PriceQuote {
        price: Money::from_decimal(manual_unit_price).round_to_cents(),
        provenance: PriceProvenance::Manual,
        as_of: now,
        daily_change: None,
        daily_change_pct: None,
    }
}

/// Persist CSV-derived `manual_unit_price` + `SPY` `benchmark_base_price` on
/// uploaded positions so unpriced holdings retain their real value and track
/// S&P 500 swings from the upload timestamp.
#[cfg(feature = "server")]
pub(crate) async fn save_position_fallback_prices(
    db: &sea_orm::DatabaseConnection,
    market: &dyn budget_domain::portfolio::MarketDataProvider,
    user_id: budget_domain::ids::UserId,
    account_label: &str,
    uploaded: &[UploadedPositionDto],
) {
    use rust_decimal::Decimal;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    use std::str::FromStr;

    let any_unit = uploaded.iter().any(|p| {
        p.unit_price
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    });
    if !any_unit {
        return;
    }

    let spy_base: Option<Decimal> = match budget_domain::portfolio::Ticker::try_new("SPY") {
        Ok(t) => market
            .quote(&t)
            .await
            .ok()
            .flatten()
            .map(|q| q.price.as_decimal())
            .filter(|d| *d > Decimal::ZERO),
        Err(_) => None,
    };

    for row in uploaded {
        let Some(unit_dec) = row
            .unit_price
            .as_deref()
            .and_then(|s| Decimal::from_str(s.trim()).ok())
            .filter(|d| *d > Decimal::ZERO)
        else {
            continue;
        };
        let ticker = row.ticker.trim().to_ascii_uppercase();
        let stmt = Statement::from_sql_and_values(
            DbBackend::Postgres,
            r"
            UPDATE positions
            SET manual_unit_price = $4,
                benchmark_base_price = COALESCE($5, benchmark_base_price)
            WHERE user_id = $1 AND account_label = $2 AND ticker = $3
            ",
            vec![
                user_id.value().into(),
                account_label.to_owned().into(),
                ticker.into(),
                unit_dec.into(),
                spy_base.into(),
            ],
        );
        let _ = db.execute(stmt).await;
    }
}

#[cfg(feature = "server")]
async fn load_position_fallback_prices(
    db: &sea_orm::DatabaseConnection,
    user_id: budget_domain::ids::UserId,
) -> std::collections::BTreeMap<
    (String, String),
    (rust_decimal::Decimal, Option<rust_decimal::Decimal>),
> {
    use rust_decimal::Decimal;
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    use std::collections::BTreeMap;

    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        r"
        SELECT account_label, ticker, manual_unit_price, benchmark_base_price
        FROM positions
        WHERE user_id = $1 AND manual_unit_price IS NOT NULL
        ",
        vec![user_id.value().into()],
    );
    let mut out = BTreeMap::new();
    if let Ok(rows) = db.query_all(stmt).await {
        for row in rows {
            if let (Ok(acct), Ok(ticker), Ok(unit)) = (
                row.try_get::<String>("", "account_label"),
                row.try_get::<String>("", "ticker"),
                row.try_get::<Decimal>("", "manual_unit_price"),
            ) {
                let bench: Option<Decimal> = row.try_get("", "benchmark_base_price").ok().flatten();
                out.insert((acct, ticker), (unit, bench));
            }
        }
    }
    out
}

#[cfg(feature = "server")]
async fn load_trailing_12m_dividends(
    db: &sea_orm::DatabaseConnection,
) -> std::collections::BTreeMap<String, rust_decimal::Decimal> {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    use std::collections::BTreeMap;

    let stmt = Statement::from_string(
        DbBackend::Postgres,
        r"
        SELECT ticker, SUM(amount_per_share) AS annual_div
        FROM dividend_events
        WHERE pay_date >= CURRENT_DATE - INTERVAL '365 days'
        GROUP BY ticker
        ",
    );
    let mut out = BTreeMap::new();
    if let Ok(rows) = db.query_all(stmt).await {
        for row in rows {
            if let (Ok(ticker), Ok(annual_div)) = (
                row.try_get::<String>("", "ticker"),
                row.try_get::<rust_decimal::Decimal>("", "annual_div"),
            ) {
                out.insert(ticker, annual_div);
            }
        }
    }
    out
}

/// The allowed Gemini model ids for the review dropdown (Zach's locked
/// decision #1). The view renders these as a `<select>`; `run_review` validates
/// the chosen id against this same list.
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 503 if the real path is
/// selected but `GEMINI_MODEL_IDS` resolution yields nothing (a misconfigured
/// prod — never silently empty).
#[allow(clippy::unused_async)]
#[server]
pub async fn list_models() -> Result<Vec<String>, ServerFnError> {
    use crate::services::gate::require_authed_user;

    let _user = require_authed_user().await?;
    let state = crate::server_state::PortfolioState::extract().await?;
    crate::services::model_tiers::server::refresh_picks(&state).await;
    let models = allowed_model_ids();
    if models.is_empty() {
        return Err(ServerFnError::ServerError {
            message: "no Gemini model ids configured (GEMINI_MODEL_IDS)".to_owned(),
            code: 503,
            details: None,
        });
    }
    Ok(models)
}

/// Run the AI portfolio review for the authenticated user (`§Phase 6`).
///
/// Gate FIRST (`BUDGET-AUTH-GATE-1`) → extract state → validate the chosen
/// `model_id` against the allow-list (`ORCH-TRAINING-CUTOFF-1`) → build the
/// review use-case for that model (mock or real `GeminiAdvisor`) →
/// `generate_portfolio_review` → `review_run_to_dto`. Returns `Ok` even for
/// `MalformedOutput` / `EmptyPortfolio` (the terminal state communicates the
/// outcome); only a retryable transport failure surfaces as an error.
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 422-shaped 400 if `model_id`
/// is not in the allow-list; 503 if the real path is selected but its
/// prerequisites (`KEY_VAULT_URL` / `GEMINI_MODEL_IDS`) are missing; 500 on a
/// transport / persistence failure.
/// Whether the review answers against the owner's goals (`PORTFOLIO_REVIEW_GOALS`
/// = `on`, `true` or `1`). Off by default: the review is then one summary of
/// today's market and the holdings' moves.
#[cfg(feature = "server")]
fn review_goals_enabled() -> bool {
    std::env::var("PORTFOLIO_REVIEW_GOALS")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "on" | "true" | "1"))
}

/// Give the review the owner's goals and rounded projection figures (stage
/// 4). A failed read never blocks the review: it runs without goals, as it
/// did before stage 4, and the failure is logged.
#[cfg(feature = "server")]
async fn with_goals(
    service: budget_app_services::GeneratePortfolioReview,
    retirement: &crate::server_state::retirement::RetirementState,
    ledger: &crate::server_state::MonthViewState,
    user_id: budget_domain::ids::UserId,
    now: chrono::DateTime<chrono::Utc>,
) -> budget_app_services::GeneratePortfolioReview {
    let projection = budget_app_services::retirement_projection(
        &retirement.goals,
        retirement.snapshot_reads.as_ref(),
        budget_app_services::LedgerRepos {
            months: ledger.months.as_ref(),
            transactions: ledger.transactions.as_ref(),
            funds: ledger.funds.as_ref(),
        },
        user_id,
        now,
    )
    .await;
    match projection {
        Ok(report) => service.with_projection(report),
        Err(e) => {
            tracing::warn!(error = %e, "review: retirement projection unavailable; reviewing without goals");
            service
        }
    }
}

#[allow(clippy::unused_async)]
#[server]
pub async fn run_review(model_id: String) -> Result<ReviewResultDto, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let (state, retirement, ledger) = tokio::try_join!(
        PortfolioState::extract(),
        crate::server_state::retirement::RetirementState::extract(),
        crate::server_state::MonthViewState::extract(),
    )?;

    crate::services::model_tiers::server::refresh_picks(&state).await;
    // Validate the chosen model id against the allow-list (locked decision #1).
    // A model id NOT in the list is a typed 400 (a tampered/stale client choice),
    // never silently honored.
    let allowed = allowed_model_ids();
    if !allowed.iter().any(|m| m == &model_id) {
        return Err(ServerFnError::ServerError {
            message: format!("model id '{model_id}' is not an allowed model"),
            code: 400,
            details: None,
        });
    }

    // Build the review use-case for the chosen model (mock or real GeminiAdvisor).
    // The real path 503s here if its prerequisites are missing — a misconfigured
    // prod can NEVER silently reach the mock (mirrors PLAID_MODE=mock).
    let service =
        state
            .build_review_service(&model_id)
            .map_err(|e| ServerFnError::ServerError {
                message: e,
                code: 503,
                details: None,
            })?;

    let now = chrono::Utc::now();
    // The goals section is switched off unless `PORTFOLIO_REVIEW_GOALS` is on
    // (owner decision 2026-12-10: the goal inputs need more thought; the market
    // summary is what helps today). The goals code stays wired behind it.
    let service = if review_goals_enabled() {
        with_goals(service, &retirement, &ledger, user.id(), now).await
    } else {
        service.with_kind(budget_domain::portfolio::ReviewKind::MarketSummary)
    };

    let run = service
        .generate_portfolio_review(user.id(), now)
        .await
        .map_err(|e| {
            let (code, message) = review_failure(&e);
            ServerFnError::ServerError {
                message,
                code,
                details: None,
            }
        })?;

    let mut dto = review_run_to_dto(&run);
    dto.fallback_note = fallback_note(&model_id, &run.model_id);
    // Holdings that moved with no headline: ask Google Search (real path only;
    // the mock path makes no network calls). A failure here never fails the
    // review; it is reported in a note.
    if let crate::server_state::PortfolioAdvisorMode::Real { vault } = &state.advisor_mode {
        let moves = unexplained_moves(&run.snapshot);
        if !moves.is_empty() {
            let tickers: Vec<&str> = moves.iter().map(|m| m.ticker.as_str()).collect();
            // Start at the model that just answered (a busy chosen model
            // would only waste the retries again), then fall back below it.
            let research = budget_infrastructure::GeminiWebResearch::new(
                std::sync::Arc::clone(vault),
                run.model_id.clone(),
            )
            .with_fallbacks(&allowed)
            .explain_moves(&moves, run.snapshot.captured_at.date_naive())
            .await;
            match research {
                Ok(Some(r)) => {
                    dto.web_research = Some(WebResearchDto {
                        text: r.text,
                        sources: r
                            .sources
                            .into_iter()
                            .map(|s| WebSourceDto {
                                title: s.title,
                                uri: s.uri,
                            })
                            .collect(),
                        search_suggestions_html: r.search_suggestions_html,
                    });
                }
                Ok(None) => {
                    dto.web_research_note = Some(format!(
                        "Google Search found no sourced explanation today for: {}.",
                        tickers.join(", ")
                    ));
                }
                Err(budget_domain::portfolio::AdvisorError::RateLimited(e)) => {
                    // Seen live 2026-12-10: a key whose plan has no search
                    // grounding quota gets 429 on every grounded call while plain
                    // calls work.
                    tracing::warn!(error = %e, "review: web research refused by quota");
                    dto.web_research_note = Some(format!(
                        "Google Search research for {} was refused by the Gemini API quota. \
                         Search grounding needs quota on the Gemini API project (billing \
                         enabled); the review itself is unaffected.",
                        tickers.join(", ")
                    ));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "review: web research failed");
                    dto.web_research_note = Some(format!(
                        "Google Search research was unavailable this time (for {}).",
                        tickers.join(", ")
                    ));
                }
            }
        }
    }
    Ok(dto)
}

/// The newest saved reviews for the "Past reviews" list (backlog item 25),
/// light rows only.
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 500 on a read failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn list_past_reviews() -> Result<Vec<PastReviewDto>, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;
    let rows = state
        .review_runs
        .list_summaries(user.id(), PAST_REVIEWS_SHOWN)
        .await
        .map_err(|e| internal_error(e.to_string()))?;
    Ok(rows.iter().map(past_review_to_dto).collect())
}

/// Reopen one saved review exactly as it was shown (same cards, news and
/// links), labelled with when it ran. Owner-scoped: another user's id is 404.
///
/// # Errors
/// `ServerFnError` (401) without a valid session; 404 if the run is not the
/// user's; 500 on a read failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn open_past_review(run_id: Uuid) -> Result<ReviewResultDto, ServerFnError> {
    use crate::server_state::PortfolioState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = PortfolioState::extract().await?;
    let run = state
        .review_runs
        .get_for_user(user.id(), budget_domain::ids::ReviewRunId::new(run_id))
        .await
        .map_err(|e| internal_error(e.to_string()))?
        .ok_or_else(|| ServerFnError::ServerError {
            message: "That saved review was not found.".to_owned(),
            code: 404,
            details: None,
        })?;
    let mut dto = review_run_to_dto(&run);
    dto.from_label = Some(format!("Saved review from {}", format_et(run.occurred_at)));
    Ok(dto)
}

// ---------------------------------------------------------------------------
// Tests — pure conversion helpers (ORCH-NEW-PATH-TESTS-1)
// ---------------------------------------------------------------------------
#[cfg(all(test, feature = "server"))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use budget_domain::enums::AccountType;
    use budget_domain::ids::{PositionId, UserId};
    use budget_domain::money::Money;
    use chrono::Utc;

    #[test]
    fn account_type_round_trips_through_string() {
        for t in [
            AccountType::Checking,
            AccountType::Credit,
            AccountType::Savings,
            AccountType::Investment,
            AccountType::Other,
        ] {
            let s = account_type_to_string(t);
            assert_eq!(account_type_from_string(s), Ok(t));
        }
    }

    #[test]
    fn account_type_from_unknown_string_errors() {
        assert!(account_type_from_string("brokerage").is_err());
    }

    #[test]
    fn add_position_dto_to_domain_parses_shares_and_cost_basis() {
        let input = AddPositionDto {
            ticker: "aapl".to_owned(),
            account_label: "Fidelity Roth".to_owned(),
            account_type: "investment".to_owned(),
            shares: "10.5".to_owned(),
            cost_basis: Some("1500.00".to_owned()),
        };
        let id = PositionId::generate();
        let user_id = UserId::generate();
        let now = Utc::now();
        let pos = add_position_dto_to_domain(id, user_id, &input, now).unwrap();

        // ticker is normalised to uppercase by Ticker::try_new.
        assert_eq!(pos.ticker.as_str(), "AAPL");
        assert_eq!(pos.account_type, AccountType::Investment);
        assert_eq!(pos.shares, rust_decimal::Decimal::new(105, 1));
        assert_eq!(pos.cost_basis, Some(Money::from_minor(150_000)));
        assert_eq!(pos.id, id);
        assert_eq!(pos.user_id, user_id);
    }

    #[test]
    fn add_position_dto_blank_cost_basis_is_none() {
        let input = AddPositionDto {
            ticker: "MSFT".to_owned(),
            account_label: "Brokerage".to_owned(),
            account_type: "investment".to_owned(),
            shares: "3".to_owned(),
            cost_basis: Some("   ".to_owned()),
        };
        let pos = add_position_dto_to_domain(
            PositionId::generate(),
            UserId::generate(),
            &input,
            Utc::now(),
        )
        .unwrap();
        assert_eq!(pos.cost_basis, None);
    }

    #[test]
    fn add_position_dto_rejects_bad_ticker_and_shares() {
        let bad_ticker = AddPositionDto {
            ticker: "AA1".to_owned(),
            account_label: "x".to_owned(),
            account_type: "investment".to_owned(),
            shares: "1".to_owned(),
            cost_basis: None,
        };
        assert!(
            add_position_dto_to_domain(
                PositionId::generate(),
                UserId::generate(),
                &bad_ticker,
                Utc::now()
            )
            .is_err()
        );

        let bad_shares = AddPositionDto {
            ticker: "AAPL".to_owned(),
            account_label: "x".to_owned(),
            account_type: "investment".to_owned(),
            shares: "not-a-number".to_owned(),
            cost_basis: None,
        };
        assert!(
            add_position_dto_to_domain(
                PositionId::generate(),
                UserId::generate(),
                &bad_shares,
                Utc::now()
            )
            .is_err()
        );
    }

    #[test]
    fn position_to_dto_renders_fields() {
        let input = AddPositionDto {
            ticker: "NVDA".to_owned(),
            account_label: "Taxable".to_owned(),
            account_type: "investment".to_owned(),
            shares: "5".to_owned(),
            cost_basis: None,
        };
        let pos = add_position_dto_to_domain(
            PositionId::generate(),
            UserId::generate(),
            &input,
            Utc::now(),
        )
        .unwrap();
        let dto = position_to_dto(&pos);
        assert_eq!(dto.ticker, "NVDA");
        assert_eq!(dto.account_type, "investment");
        assert_eq!(dto.shares, "5");
        assert_eq!(dto.cost_basis, None);
        assert_eq!(dto.id, pos.id.value());
        assert!(!dto.drip_enabled, "a freshly-added holding is DRIP-off");
    }

    // -- Phase 7.4: per-account upload upsert DTO parsing ---------------------

    #[test]
    fn uploaded_dto_to_domain_parses_ticker_shares_and_cost_basis() {
        let input = UploadedPositionDto {
            ticker: "aapl".to_owned(),
            shares: "12.5".to_owned(),
            cost_basis: Some("1800.00".to_owned()),
            unit_price: None,
        };
        let domain = uploaded_dto_to_domain(&input).unwrap();
        assert_eq!(domain.ticker.as_str(), "AAPL", "ticker normalised");
        assert_eq!(domain.shares, rust_decimal::Decimal::new(125, 1));
        assert_eq!(domain.cost_basis, Some(Money::from_minor(180_000)));
    }

    #[test]
    fn uploaded_dto_blank_cost_basis_is_none() {
        let input = UploadedPositionDto {
            ticker: "MSFT".to_owned(),
            shares: "3".to_owned(),
            cost_basis: Some("  ".to_owned()),
            unit_price: None,
        };
        assert_eq!(uploaded_dto_to_domain(&input).unwrap().cost_basis, None);
    }

    #[test]
    fn uploaded_dto_rejects_bad_ticker_and_shares() {
        let bad_ticker = UploadedPositionDto {
            ticker: "A1B".to_owned(),
            shares: "1".to_owned(),
            cost_basis: None,
            unit_price: None,
        };
        assert!(uploaded_dto_to_domain(&bad_ticker).is_err());
        let bad_shares = UploadedPositionDto {
            ticker: "AAPL".to_owned(),
            shares: "nope".to_owned(),
            cost_basis: None,
            unit_price: None,
        };
        assert!(uploaded_dto_to_domain(&bad_shares).is_err());
    }

    #[test]
    fn fallback_proxy_quote_scales_csv_unit_price_by_spy_move() {
        let now = chrono::Utc::now();
        let spy = PriceQuote {
            price: Money::from_minor(55_000), // $550.00 (+10% vs $500.00 base)
            provenance: PriceProvenance::Market {
                source: "finnhub".to_owned(),
            },
            as_of: now,
            daily_change: Some(Money::from_minor(550)),
            daily_change_pct: Some(rust_decimal::Decimal::new(100, 2)), // +1.00%
        };
        let q = compute_fallback_proxy_quote(
            rust_decimal::Decimal::new(10_000, 2), // $100.00 CSV unit price
            Some(rust_decimal::Decimal::new(50_000, 2)), // $500.00 SPY at upload
            Some(&spy),
            now,
        );
        assert_eq!(q.price, Money::from_minor(11_000)); // $110.00
        assert_eq!(q.daily_change, Some(Money::from_minor(110))); // +$1.10
        assert_eq!(q.daily_change_pct, Some(rust_decimal::Decimal::new(100, 2)));
    }

    #[test]
    fn cash_balance_dto_round_trips_through_domain() {
        let dto = CashBalanceDto {
            id: None,
            account_label: "Emergency Fund".to_owned(),
            balance: "5000.00".to_owned(),
            reserved: true,
        };
        let domain = cash_balance_dto_to_domain(&dto).unwrap();
        assert_eq!(domain.balance, Money::from_minor(500_000));
        assert!(domain.reserved);

        let back = cash_balance_to_dto(None, &domain);
        assert_eq!(back.account_label, "Emergency Fund");
        assert!(back.reserved);
        // The decimal string is normalised (5000.00 -> "5000.00").
        assert_eq!(back.balance, "5000.00");
    }

    #[test]
    fn cash_balance_dto_rejects_bad_balance() {
        let dto = CashBalanceDto {
            id: None,
            account_label: "x".to_owned(),
            balance: "not-money".to_owned(),
            reserved: false,
        };
        assert!(cash_balance_dto_to_domain(&dto).is_err());
    }

    // -- Phase 3: snapshot DTO mapping ---------------------------------------

    use budget_domain::portfolio::{
        NetWorth, PortfolioSnapshot, Position, PriceProvenance, PriceQuote, PricedPosition,
        ShareProvenance, Ticker,
    };

    fn priced(ticker: &str, shares: i64, mv_cents: Option<i64>, fresh: bool) -> PricedPosition {
        let now = Utc::now();
        let position = Position {
            id: PositionId::generate(),
            user_id: UserId::generate(),
            ticker: Ticker::try_new(ticker).unwrap(),
            account_label: "Brokerage".to_owned(),
            account_type: AccountType::Investment,
            shares: rust_decimal::Decimal::new(shares, 0),
            cost_basis: None,
            drip_enabled: false,
            baseline_as_of: now,
            created_at: now,
            updated_at: now,
        };
        let quote = mv_cents.map(|_| PriceQuote {
            price: Money::from_minor(18_000),
            provenance: PriceProvenance::Market {
                source: "finnhub".to_owned(),
            },
            // Fresh = now; stale = 48h ago (>= STALE_AFTER_HOURS).
            as_of: if fresh {
                now
            } else {
                now - chrono::Duration::hours(48)
            },
            daily_change: None,
            daily_change_pct: None,
        });
        PricedPosition {
            position,
            quote,
            market_value: mv_cents.map(Money::from_minor),
            share_provenance: ShareProvenance::Uploaded,
        }
    }

    fn snapshot(positions: Vec<PricedPosition>, total_invested_cents: i64) -> PortfolioSnapshot {
        PortfolioSnapshot {
            user_id: UserId::generate(),
            positions,
            cash_balances: vec![],
            buffer_total: Money::ZERO,
            net_worth: NetWorth {
                total_cash: Money::ZERO,
                total_positions: Money::from_minor(total_invested_cents),
                liabilities: Money::ZERO,
                total: Money::from_minor(total_invested_cents),
            },
            total_invested: Money::from_minor(total_invested_cents),
            captured_at: Utc::now(),
            market_news: Vec::new(),
            goals: None,
            review_kind: budget_domain::portfolio::ReviewKind::Recommendations,
            news: Vec::new(),
        }
    }

    #[test]
    fn snapshot_dto_renders_pct_to_one_dp_and_skips_unresolved() {
        // AAPL $1800 of $4300 -> 41.86% -> "41.9"; NVDA unresolved -> None pct.
        let snap = snapshot(
            vec![
                priced("AAPL", 10, Some(180_000), true),
                priced("NVDA", 5, None, true),
            ],
            430_000,
        );
        let dto = snapshot_to_dto(&snap);
        let aapl = dto.positions.iter().find(|p| p.ticker == "AAPL").unwrap();
        assert_eq!(aapl.pct_of_portfolio, Some("41.9".to_owned()));
        assert_eq!(aapl.market_value, Some("1800.00".to_owned()));
        assert_eq!(aapl.provenance, Some("market:finnhub".to_owned()));
        assert!(!aapl.is_stale);

        let nvda = dto.positions.iter().find(|p| p.ticker == "NVDA").unwrap();
        assert_eq!(nvda.pct_of_portfolio, None);
        assert_eq!(nvda.market_value, None);
        assert!(nvda.is_stale, "an unresolved quote is stale");
        assert_eq!(nvda.price, None);
    }

    #[test]
    fn snapshot_dto_flags_old_quote_as_stale() {
        let snap = snapshot(vec![priced("AAPL", 10, Some(180_000), false)], 180_000);
        let dto = snapshot_to_dto(&snap);
        assert!(dto.positions[0].is_stale, "a 48h-old quote is stale");
    }

    #[test]
    fn snapshot_dto_pct_is_none_when_total_invested_zero() {
        // Resolved market_value but total_invested 0 -> no division.
        let snap = snapshot(vec![priced("AAPL", 10, Some(0), true)], 0);
        let dto = snapshot_to_dto(&snap);
        assert_eq!(dto.positions[0].pct_of_portfolio, None);
    }

    // -- Phase 7.4: provenance badge (RUST-DIOXUS-10 boundary) ----------------

    #[test]
    fn uploaded_provenance_has_no_estimated_badge() {
        let (estimated, badge) = share_provenance_to_badge(&ShareProvenance::Uploaded);
        assert!(!estimated);
        assert_eq!(badge, None);
    }

    #[test]
    fn drip_estimated_provenance_renders_a_human_badge() {
        // The raw discriminant + events_applied/baseline never cross; only the
        // human string does (RUST-DIOXUS-10).
        let badge = share_provenance_to_badge(&ShareProvenance::DripEstimated {
            events_applied: 2,
            baseline_as_of: chrono::DateTime::parse_from_rfc3339("2026-01-15T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        });
        assert!(badge.0, "shares_estimated is true");
        let label = badge.1.unwrap();
        assert!(label.contains("estimated"));
        assert!(label.contains('2'));
        assert!(label.contains("dividends"), "plural for >1 event");
        assert!(label.contains("2026-01-15"));
    }

    #[test]
    fn drip_estimated_singular_dividend_label() {
        let badge = share_provenance_to_badge(&ShareProvenance::DripEstimated {
            events_applied: 1,
            baseline_as_of: Utc::now(),
        });
        let label = badge.1.unwrap();
        assert!(label.contains("1 dividend "), "singular for one event");
    }

    #[test]
    fn snapshot_dto_carries_estimated_badge_through_to_priced_row() {
        // An end-to-end check that the DRIP label survives snapshot -> DTO.
        let mut pp = priced("AAPL", 10, Some(180_000), true);
        pp.share_provenance = ShareProvenance::DripEstimated {
            events_applied: 3,
            baseline_as_of: Utc::now(),
        };
        let snap = snapshot(vec![pp], 180_000);
        let dto = snapshot_to_dto(&snap);
        assert!(dto.positions[0].shares_estimated);
        assert!(
            dto.positions[0]
                .estimated_badge
                .as_ref()
                .unwrap()
                .contains("3 dividends")
        );
    }

    // -- Phase 6: review_run_to_dto + AI config (ORCH-NEW-PATH-TESTS-1) -------

    use budget_domain::ids::ReviewRunId;
    use budget_domain::portfolio::{
        Claim, ClaimSubject, Confidence, Recommendation, ReviewRun, ReviewTerminalState,
        UnverifiedReason, ValidationOutcome,
    };

    /// A canonical snapshot: AAPL $1800 in an INVESTMENT account (tax-relevant)
    /// + a $5000 reserved buffer. Drives the `tax_note` + reconcile assertions.
    fn review_snapshot() -> PortfolioSnapshot {
        let mut snap = snapshot(vec![priced("AAPL", 10, Some(180_000), true)], 180_000);
        snap.buffer_total = Money::from_minor(500_000);
        snap.net_worth.total = Money::from_minor(680_000);
        snap
    }

    #[test]
    fn only_notable_unexplained_live_moves_are_researched_biggest_first() {
        fn moved(ticker: &str, pct: i64, source: &str) -> PricedPosition {
            let mut pp = priced(ticker, 1, Some(10_000), true);
            if let Some(q) = pp.quote.as_mut() {
                q.daily_change_pct = Some(rust_decimal::Decimal::new(pct, 2));
                q.provenance = PriceProvenance::Market {
                    source: source.to_owned(),
                };
            }
            pp
        }
        let mut snap = snapshot(
            vec![
                moved("AAPL", -150, "finnhub"), // -1.50%, has a headline below
                moved("MSFT", -241, "finnhub"), // -2.41%
                moved("NVDA", 310, "stooq"),    // +3.10%
                moved("VOO", 40, "finnhub"),    // +0.40%: too small
                moved("ONMX", -500, "plaid"),   // Plaid-priced fund: no ticker news
                moved("MSFT", -241, "finnhub"), // same ticker in a second account
            ],
            50_000,
        );
        snap.news = vec![budget_domain::market_news::NewsItem {
            ticker: Ticker::try_new("AAPL").unwrap(),
            id: "1".to_owned(),
            headline: "AAPL slips".to_owned(),
            summary: String::new(),
            source: "Reuters".to_owned(),
            url: "https://example.test/1".to_owned(),
            published_at: Utc::now(),
        }];
        let moves = unexplained_moves(&snap);
        let got: Vec<(&str, &str)> = moves
            .iter()
            .map(|m| (m.ticker.as_str(), m.change_pct.as_str()))
            .collect();
        assert_eq!(got, [("NVDA", "3.10"), ("MSFT", "-2.41")]);
    }

    fn rec(subject: ClaimSubject, cited_cents: i64) -> Recommendation {
        Recommendation {
            title: "Do a thing".to_owned(),
            rationale: "Because reasons".to_owned(),
            confidence: Confidence::Medium,
            claims: vec![Claim {
                subject,
                cited_value: Money::from_minor(cited_cents),
                cited_percentage: None,
            }],
        }
    }

    fn run_with(
        recommendations: Vec<Recommendation>,
        outcomes: Vec<(usize, ValidationOutcome)>,
        terminal_state: ReviewTerminalState,
        raw_output: &str,
    ) -> ReviewRun {
        ReviewRun {
            id: ReviewRunId::generate(),
            user_id: UserId::generate(),
            model_id: "gemini-2.5-pro".to_owned(),
            prompt_hash: "hash".to_owned(),
            raw_output: raw_output.to_owned(),
            snapshot: review_snapshot(),
            recommendations,
            outcomes,
            terminal_state,
            prompt_tokens: Some(1),
            completion_tokens: Some(2),
            finish_reason: Some("STOP".to_owned()),
            latency_ms: 5,
            occurred_at: Utc::now(),
        }
    }

    #[test]
    fn review_run_to_dto_renders_a_verified_completed_run_with_tax_note() {
        // AAPL position claim matching ground truth -> Verified; the holding is in
        // an Investment account -> tax_note present.
        let run = run_with(
            vec![rec(
                ClaimSubject::Position {
                    ticker: Ticker::try_new("AAPL").unwrap(),
                },
                180_000,
            )],
            vec![(0, ValidationOutcome::Verified)],
            ReviewTerminalState::Completed,
            "{\"recommendations\":[]}",
        );
        let dto = review_run_to_dto(&run);
        assert_eq!(dto.terminal_state, ReviewTerminalStateDto::Completed);
        assert_eq!(dto.recommendations.len(), 1);
        let card = &dto.recommendations[0];
        assert_eq!(card.confidence, "medium");
        assert_eq!(card.badge, ValidationBadgeDto::Verified);
        assert_eq!(card.claims[0].subject, "AAPL market value");
        assert_eq!(card.claims[0].badge, ValidationBadgeDto::Verified);
        assert!(
            card.tax_note.is_some(),
            "an Investment-account claim gets a tax note"
        );
        // The standing disclaimer is always present.
        assert_eq!(dto.disclaimer, PORTFOLIO_REVIEW_DISCLAIMER);
    }

    #[test]
    fn review_run_to_dto_renders_an_unverified_claim_with_a_human_reason() {
        // A wrong AAPL figure -> ValueMismatch; the badge carries a HUMAN string,
        // never the raw code (RUST-DIOXUS-10).
        let run = run_with(
            vec![rec(
                ClaimSubject::Position {
                    ticker: Ticker::try_new("AAPL").unwrap(),
                },
                5_000_000, // $50,000 hallucination vs $1800 truth
            )],
            vec![(
                0,
                ValidationOutcome::Unverified(UnverifiedReason::ValueMismatch {
                    cited: Money::from_minor(5_000_000),
                    ground_truth: Money::from_minor(180_000),
                }),
            )],
            ReviewTerminalState::NoVerifiableInsights,
            "{}",
        );
        let dto = review_run_to_dto(&run);
        let card = &dto.recommendations[0];
        match &card.badge {
            ValidationBadgeDto::Unverified { reason } => {
                assert!(reason.contains("50000") || reason.contains("1800"));
            }
            ValidationBadgeDto::Verified => panic!("expected an unverified badge"),
        }
    }

    #[test]
    fn review_run_to_dto_renders_a_malformed_run_with_no_recommendations() {
        let run = run_with(
            vec![],
            vec![],
            ReviewTerminalState::MalformedOutput,
            "not json at all",
        );
        let dto = review_run_to_dto(&run);
        assert_eq!(dto.terminal_state, ReviewTerminalStateDto::MalformedOutput);
        assert!(dto.recommendations.is_empty());
        assert_eq!(dto.disclaimer, PORTFOLIO_REVIEW_DISCLAIMER);
    }

    #[test]
    fn tax_note_absent_for_a_buffer_only_recommendation() {
        // A Buffer claim touches no investment holding -> no tax note.
        let run = run_with(
            vec![rec(ClaimSubject::Buffer, 500_000)],
            vec![(0, ValidationOutcome::Verified)],
            ReviewTerminalState::Completed,
            "{}",
        );
        let dto = review_run_to_dto(&run);
        assert_eq!(dto.recommendations[0].tax_note, None);
    }

    #[test]
    fn subject_to_display_renders_cost_basis_gain() {
        let s = subject_to_display(&ClaimSubject::CostBasisGain {
            ticker: Ticker::try_new("AAPL").unwrap(),
        });
        assert_eq!(s, "AAPL unrealized gain");
    }

    #[test]
    fn past_reviews_show_eastern_time_and_a_title() {
        use budget_domain::ids::ReviewRunId;
        use budget_domain::portfolio::{ReviewRunSummary, ReviewTerminalState};
        use chrono::TimeZone;
        // 20:31 UTC on Dec 10 is 3:31 PM in New York (EST, UTC-5).
        let at = chrono::Utc
            .with_ymd_and_hms(2026, 12, 10, 20, 31, 0)
            .unwrap();
        assert_eq!(format_et(at), "Dec 10, 2026, 3:31 PM ET");
        let summary = ReviewRunSummary {
            id: ReviewRunId::generate(),
            model_id: "gemini-3.8-flash".to_owned(),
            terminal_state: ReviewTerminalState::Completed,
            first_title: Some("Today's market".to_owned()),
            occurred_at: at,
        };
        let dto = past_review_to_dto(&summary);
        assert_eq!(dto.title, "Today's market");
        assert_eq!(dto.when, "Dec 10, 2026, 3:31 PM ET");
        let no_cards = ReviewRunSummary {
            first_title: None,
            terminal_state: ReviewTerminalState::MalformedOutput,
            ..summary
        };
        assert_eq!(
            past_review_to_dto(&no_cards).title,
            "Unreadable model output"
        );
    }

    #[test]
    fn fallback_note_names_both_models_only_when_they_differ() {
        assert_eq!(fallback_note("big", "big"), None);
        assert_eq!(fallback_note("big", ""), None);
        assert_eq!(
            fallback_note("gemini-4-hydrogen", "gemini-3.8-flash").as_deref(),
            Some("Written by gemini-3.8-flash because gemini-4-hydrogen was busy.")
        );
    }

    #[test]
    fn a_busy_gemini_failure_reads_plainly_and_is_a_503() {
        use budget_app_services::ServiceError;
        use budget_domain::portfolio::AdvisorError;
        let busy = ServiceError::AdvisorTransport(
            AdvisorError::Unavailable(
                "gemini busy on every model: big (503 busy), lite (503 busy)".to_owned(),
            )
            .to_string(),
        );
        let (code, msg) = review_failure(&busy);
        assert_eq!(code, 503);
        assert!(msg.starts_with("Gemini is overloaded right now"), "{msg}");
        assert!(
            msg.contains("Tried: big (503 busy), lite (503 busy)."),
            "{msg}"
        );

        let quota = ServiceError::AdvisorTransport(
            AdvisorError::RateLimited(
                "gemini refused every model: big (429 rate limited)".to_owned(),
            )
            .to_string(),
        );
        assert_eq!(review_failure(&quota).0, 429);

        let other = ServiceError::AdvisorTransport("secret vault failure: x".to_owned());
        let (code, msg) = review_failure(&other);
        assert_eq!(code, 500);
        assert!(msg.contains("secret vault failure"));
    }

    #[test]
    fn parse_model_ids_seeded_default() {
        // The seeded-default string parses to the free-tier-verified Gemini
        // models (ORCH-TRAINING-CUTOFF-1: confirmed against Zach's AI Studio
        // rate-limits table; gemini-2.5-pro is deprecated and 0/0/0 on free).
        assert_eq!(
            parse_model_ids(DEFAULT_GEMINI_MODEL_IDS),
            vec![
                "gemini-4-hydrogen",
                "gemini-3.8-flash",
                "gemini-3.5-flash-lite"
            ]
        );
    }

    #[test]
    fn parse_model_ids_trims_dedups_and_preserves_order() {
        assert_eq!(parse_model_ids(" a , b ,a, ,c "), vec!["a", "b", "c"]);
        assert!(parse_model_ids("   ").is_empty());
        assert!(parse_model_ids("").is_empty());
    }
}

#[cfg(all(test, feature = "server"))]
mod figure_tag_tests {
    use rust_decimal::Decimal;

    use budget_domain::review_goals::{FigureUnit, ReviewFigure, ReviewGoals};

    use super::fill_figures;

    fn goals() -> ReviewGoals {
        ReviewGoals {
            base_year: Some(2026),
            retirement_ages: vec![55],
            after_tax: true,
            figures: vec![ReviewFigure {
                id: "gap_55_mid_max".to_owned(),
                label: "Largest gap at 55".to_owned(),
                value: Decimal::from(412_000),
                unit: FigureUnit::Dollars,
            }],
            not_computed: vec![],
            access: vec![],
            estimated_accounts: vec![],
            not_investment_accounts: vec![],
            accounts_without_value: vec![],
            other_income: vec![],
        }
    }

    #[test]
    fn a_known_tag_shows_the_apps_rounded_value() {
        assert_eq!(
            fill_figures("Short by up to [fig:gap_55_mid_max] at 55.", Some(&goals())),
            "Short by up to ≈$412,000 at 55."
        );
    }

    #[test]
    fn an_unknown_tag_never_shows_a_number() {
        assert_eq!(
            fill_figures("About [fig:balance_60_mid].", Some(&goals())),
            "About [figure not found]."
        );
        assert_eq!(
            fill_figures("[fig:gap_55_mid_max]", None),
            "[figure not found]"
        );
    }

    #[test]
    fn text_without_tags_is_unchanged() {
        assert_eq!(
            fill_figures("No tags, $5 and [fig:]", Some(&goals())),
            "No tags, $5 and [fig:]"
        );
    }

    #[test]
    fn apply_unavailable_cash_subtracts_pending_untriaged_and_held_from_cash_rows() {
        use crate::services::portfolio_review::{
            AccountSummaryRowDto, AccountUnavailableCash, apply_unavailable_cash_to_summaries,
        };
        use rust_decimal::Decimal;

        let mut rows = vec![
            AccountSummaryRowDto {
                account_label: "Bank of America ••••9428".to_owned(),
                account_type: "cash".to_owned(),
                holding_count: 0,
                market_value: "6020.71".to_owned(),
                cash_balance: Some("6020.71".to_owned()),
                today_change: None,
                today_change_pct: None,
                adjusted_cost: None,
                unrealized_gain_loss: None,
                unrealized_gain_loss_pct: None,
                est_annual_div: None,
                current_yield_pct: None,
                has_estimates: false,
                estimate_reason: None,
                unavailable_cash: None,
                unavailable_reason: None,
            },
            AccountSummaryRowDto {
                account_label: "Charles Schwab ••••166".to_owned(),
                account_type: "investment".to_owned(),
                holding_count: 2,
                market_value: "12187.28".to_owned(),
                cash_balance: None,
                today_change: None,
                today_change_pct: None,
                adjusted_cost: None,
                unrealized_gain_loss: None,
                unrealized_gain_loss_pct: None,
                est_annual_div: None,
                current_yield_pct: None,
                has_estimates: false,
                estimate_reason: None,
                unavailable_cash: None,
                unavailable_reason: None,
            },
        ];

        let mut map = std::collections::HashMap::new();
        map.insert(
            "Bank of America ••••9428".to_owned(),
            AccountUnavailableCash {
                pending_outflows: Decimal::new(2_505, 2),
                untriaged_inflows: Decimal::ZERO,
                held_owed: Decimal::new(200_000, 2),
            },
        );
        // Even if an investment account appeared in the map, holdings rows are untouched.
        map.insert(
            "Charles Schwab ••••166".to_owned(),
            AccountUnavailableCash {
                pending_outflows: Decimal::new(1_000, 2),
                untriaged_inflows: Decimal::ZERO,
                held_owed: Decimal::ZERO,
            },
        );

        apply_unavailable_cash_to_summaries(&mut rows, &map);

        assert_eq!(rows[0].market_value, "3995.66");
        assert_eq!(rows[0].unavailable_cash.as_deref(), Some("2025.05"));
        assert_eq!(
            rows[0].unavailable_reason.as_deref(),
            Some("Pending: $25.05 · Held: $2000.00")
        );
        assert_eq!(rows[1].market_value, "12187.28");
        assert_eq!(rows[1].unavailable_cash, None);
    }
}
