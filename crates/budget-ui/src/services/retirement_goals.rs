//! Server functions for the "Retirement goals" section of `/account`
//! (`docs/PORTFOLIO_REVIEW_REDESIGN.md` stages 1–2, `BUDGET-AUTH-GATE-1`).
//!
//! The form posts strings (blank = not set). They are parsed and checked HERE,
//! with the domain's parsers and `validate()` (`ARCH-BOUNDARY-VALIDATION-1`);
//! the UI shows the domain's error text as is (`RUST-DIOXUS-13`). Wire types
//! are DTOs, never domain types (`ARCH-API-DTOS-1`).
//!
//! The page also shows two read-only figures computed in code: the ledger's
//! trailing 12-month cash flow, and the last day the app saved account values.
//! [`record_daily_account_snapshot`] is the hook the portfolio view calls.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// Tri-state answer for an optional yes/no field.
pub type TriState = Option<bool>;

/// The goals form as the browser holds it: every number as typed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalsFormDto {
    /// Birth year.
    pub birth_year: String,
    /// Retirement age, low end.
    pub retirement_age_low: String,
    /// Retirement age, high end.
    pub retirement_age_high: String,
    /// Net monthly spending target, low end (dollars of `spending_base_year`).
    pub spending_low: String,
    /// Net monthly spending target, high end.
    pub spending_high: String,
    /// The year whose dollars the target is in (pre-filled 2026).
    pub spending_base_year: String,
    /// Inflation, % a year.
    pub inflation_pct: String,
    /// Nominal return, % a year, low end.
    pub return_low_pct: String,
    /// Nominal return, % a year, high end.
    pub return_high_pct: String,
    /// Variable-percentage withdrawal, % OF THE BALANCE a year, low end.
    pub withdrawal_low_pct: String,
    /// Variable-percentage withdrawal, % of the balance a year, high end.
    pub withdrawal_high_pct: String,
    /// Expected tax rate in retirement, %.
    pub tax_rate_pct: String,
    /// Employer match, free text.
    pub match_text: String,
    /// Employer match, % of contributions.
    pub match_pct: String,
    /// Employer match cap, % of pay.
    pub match_cap_pct: String,
    /// Count Social Security?
    pub include_social_security: TriState,
    /// Social Security, $ a month.
    pub social_security_monthly: String,
    /// Count a pension?
    pub include_pension: TriState,
    /// Pension, $ a month.
    pub pension_monthly: String,
    /// Count a partner's income?
    pub include_partner_income: TriState,
    /// Partner income, $ a month.
    pub partner_income_monthly: String,
    /// Target allocation, free text.
    pub target_allocation: String,
    /// Standing rules, free text.
    pub standing_rules: String,
}

/// One investment account row of the profile editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProfileRowDto {
    /// The label the app knows the account by.
    pub label: String,
    /// The `accounts` row id; `None` = "no account record" (no profile can be
    /// saved until one exists).
    pub account_id: Option<uuid::Uuid>,
    /// Holdings under this label.
    pub holdings: usize,
    /// Kind code (`InvestmentAccountKind::code`), empty when not set.
    pub kind: String,
    /// Access age as typed/stored ("59.5"), empty when not set.
    pub access_age: String,
    /// Rule-of-55 answer.
    pub rule_of_55_eligible: TriState,
    /// Notes.
    pub notes: String,
    /// Whether a profile has been saved for this account.
    pub saved: bool,
}

/// One kind option for the select.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindOptionDto {
    /// The stored code.
    pub code: String,
    /// The label shown.
    pub label: String,
}

/// The ledger's trailing cash flow, formatted for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashFlowDto {
    /// "Dec 2025 – Nov 2026".
    pub window: String,
    /// Months of ledger data inside the window.
    pub months_observed: u32,
    /// Average posted income a month (dollars), when any months exist.
    pub avg_monthly_income: Option<String>,
    /// Average spending a month (dollars), when any months exist.
    pub avg_monthly_spending: Option<String>,
    /// Savings rate as a percent ("38.3"), when there is income.
    pub savings_rate_pct: Option<String>,
}

/// What the app has saved in daily account snapshots lately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotStatusDto {
    /// Most recent snapshot day (`YYYY-MM-DD`), if any in the last 30 days.
    pub last_date: Option<String>,
    /// Accounts saved that day.
    pub accounts_on_last_date: usize,
    /// Days with snapshots in the last 30 days.
    pub days_in_last_30: usize,
}

/// Everything the section needs in one round trip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetirementGoalsPageDto {
    /// The saved goals (blank strings for unset fields; base year pre-filled).
    pub goals: GoalsFormDto,
    /// Whether a goals row exists yet.
    pub goals_saved: bool,
    /// The investment accounts.
    pub accounts: Vec<AccountProfileRowDto>,
    /// The kind options, in order.
    pub kinds: Vec<KindOptionDto>,
    /// The access age the profile form pre-fills ("59.5").
    pub default_access_age: String,
    /// Ledger cash flow; `None` when it could not be computed.
    pub cash_flow: Option<CashFlowDto>,
    /// Daily snapshot status; `None` when it could not be read.
    pub snapshots: Option<SnapshotStatusDto>,
}

/// A profile as the form submits it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProfileFormDto {
    /// The account.
    pub account_id: uuid::Uuid,
    /// Kind code; empty = not set.
    pub kind: String,
    /// Access age; empty = not set.
    pub access_age: String,
    /// Rule-of-55 answer.
    pub rule_of_55_eligible: TriState,
    /// Notes.
    pub notes: String,
}

/// The monthly share of the balance for an annual withdrawal percent typed in
/// the form, for the hint under the field ("≈ 0.42% a month"). `None` when the
/// text is blank or not a number; the server still validates on save.
#[must_use]
pub fn monthly_withdrawal_hint(annual_pct: &str) -> Option<String> {
    let annual =
        budget_domain::retirement::parse_optional_decimal("withdrawal_rate_pct", annual_pct)
            .ok()
            .flatten()?;
    Some(format!(
        "{}",
        budget_domain::retirement::monthly_rate_pct(annual)
            .round_dp(3)
            .normalize()
    ))
}

/// Load the section.
///
/// # Errors
/// HTTP 401 without a session; 503 when the state is not mounted; 500 on a
/// persistence failure of the goals or the accounts (the cash-flow and
/// snapshot lines degrade to `None` instead).
#[allow(clippy::unused_async)]
#[server]
pub async fn get_retirement_goals() -> Result<RetirementGoalsPageDto, ServerFnError> {
    use crate::server_state::retirement::RetirementState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = RetirementState::extract().await?;
    let now = chrono::Utc::now();

    // Independent reads (ARCH-PARALLEL-INDEPENDENT-1).
    let (goals, accounts, cash_flow, snapshots) = tokio::join!(
        state.goals.goals(user.id()),
        state.goals.investment_accounts(user.id()),
        load_cash_flow(user.id(), now),
        load_snapshot_status(&state, user.id(), now),
    );
    let goals = goals.map_err(server::internal)?;
    let accounts = accounts.map_err(server::internal)?;

    Ok(RetirementGoalsPageDto {
        goals_saved: goals.is_some(),
        goals: goals
            .as_ref()
            .map_or_else(server::blank_form, server::goals_to_form),
        accounts: accounts.into_iter().map(server::row_to_dto).collect(),
        kinds: server::kind_options(),
        default_access_age: budget_domain::retirement::DEFAULT_ACCESS_AGE.to_string(),
        cash_flow,
        snapshots,
    })
}

/// Save the goals form.
///
/// # Errors
/// HTTP 400 naming the first bad field; 401 without a session; 503 when the
/// state is not mounted; 500 on a persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn save_retirement_goals(form: GoalsFormDto) -> Result<GoalsFormDto, ServerFnError> {
    use crate::server_state::retirement::RetirementState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = RetirementState::extract().await?;
    let now = chrono::Utc::now();
    let goals = server::form_to_goals(user.id(), &form, now).map_err(server::bad_request)?;
    let saved = state
        .goals
        .save_goals(user.id(), goals, now)
        .await
        .map_err(server::service_error)?;
    Ok(server::goals_to_form(&saved))
}

/// Save one account's profile.
///
/// # Errors
/// HTTP 400 for a bad field or an account that is not the user's; 401 without
/// a session; 503 when the state is not mounted; 500 on a persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn save_account_profile(
    input: AccountProfileFormDto,
) -> Result<AccountProfileRowDto, ServerFnError> {
    use crate::server_state::retirement::RetirementState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let state = RetirementState::extract().await?;
    let profile_input = server::form_to_profile(&input).map_err(server::bad_request)?;
    state
        .goals
        .save_profile(user.id(), profile_input, chrono::Utc::now())
        .await
        .map_err(server::service_error)?;
    let rows = state
        .goals
        .investment_accounts(user.id())
        .await
        .map_err(server::internal)?;
    rows.into_iter()
        .find(|r| r.account.as_ref().map(|a| a.id.value()) == Some(input.account_id))
        .map(server::row_to_dto)
        .ok_or_else(|| server::internal("the saved account is no longer listed"))
}

/// Save today's account values from the priced portfolio `snapshot`, at most
/// once per account per day (`budget_app_services::account_snapshots`).
///
/// Called by the portfolio view after it has priced everything. Returns at
/// once: the in-memory "already done today" check is synchronous, and the
/// write (one probe plus one insert, once a day) runs on a background task so
/// the page never waits on it. A failure is logged and retried on the next
/// visit; it never fails the page.
#[cfg(feature = "server")]
pub(crate) async fn record_daily_account_snapshot(
    snapshot: &budget_domain::portfolio::PortfolioSnapshot,
) {
    use crate::server_state::retirement::RetirementState;

    let Some(state) = RetirementState::try_extract().await else {
        return;
    };
    let date = budget_app_services::home_date(snapshot.captured_at);
    if state.snapshots.recorded_today(snapshot.user_id, date) {
        return;
    }
    let owned = snapshot.clone();
    tokio::spawn(async move {
        match state.snapshots.record_daily(&owned).await {
            Ok(outcome) => tracing::info!(?outcome, %date, "daily account snapshot"),
            Err(e) => tracing::warn!(error = %e, %date, "daily account snapshot failed"),
        }
    });
}

#[cfg(feature = "server")]
async fn load_cash_flow(
    user_id: budget_domain::ids::UserId,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<CashFlowDto> {
    use crate::server_state::MonthViewState;

    let state = MonthViewState::extract().await.ok()?;
    match budget_app_services::trailing_ledger_cash_flow(
        state.months.as_ref(),
        state.transactions.as_ref(),
        state.funds.as_ref(),
        user_id,
        now,
    )
    .await
    {
        Ok(cf) => Some(server::cash_flow_to_dto(&cf)),
        Err(e) => {
            tracing::warn!(error = %e, "ledger cash flow failed");
            None
        }
    }
}

#[cfg(feature = "server")]
async fn load_snapshot_status(
    state: &crate::server_state::retirement::RetirementState,
    user_id: budget_domain::ids::UserId,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<SnapshotStatusDto> {
    let today = budget_app_services::home_date(now);
    let since = today - chrono::Duration::days(29);
    match state.snapshot_reads.list_since(user_id, since).await {
        Ok(rows) => Some(server::snapshot_status(&rows)),
        Err(e) => {
            tracing::warn!(error = %e, "account snapshot status failed");
            None
        }
    }
}

/// Server-only mapping between the wire DTOs and the domain.
#[cfg(feature = "server")]
mod server {
    use std::collections::BTreeMap;

    use chrono::{DateTime, Utc};
    use dioxus::prelude::ServerFnError;

    use budget_app_services::{InvestmentAccountRow, ProfileInput, ServiceError};
    use budget_domain::account_snapshot::AccountValueSnapshot;
    use budget_domain::trailing_cash_flow::{LedgerCashFlow, YearMonth};
    use budget_domain::error::{DomainError, ValidationError};
    use budget_domain::ids::{AccountId, UserId};
    use budget_domain::money::Money;
    use budget_domain::retirement::{
        DEFAULT_SPENDING_BASE_YEAR, EmployerMatch, InvestmentAccountKind, OptionalRange,
        OtherIncome, RetirementGoals, optional_text, parse_optional_decimal, parse_optional_int,
        parse_optional_money,
    };

    use super::{
        AccountProfileFormDto, AccountProfileRowDto, CashFlowDto, GoalsFormDto, KindOptionDto,
        SnapshotStatusDto,
    };

    pub(super) fn internal(e: impl std::fmt::Display) -> ServerFnError {
        ServerFnError::ServerError {
            message: e.to_string(),
            code: 500,
            details: None,
        }
    }

    // By value so it slots straight into `map_err`.
    #[allow(clippy::needless_pass_by_value)]
    pub(super) fn bad_request(e: ValidationError) -> ServerFnError {
        ServerFnError::ServerError {
            message: e.to_string(),
            code: 400,
            details: None,
        }
    }

    pub(super) fn service_error(e: ServiceError) -> ServerFnError {
        match e {
            ServiceError::Domain(DomainError::Validation(v)) => bad_request(v),
            other => internal(other),
        }
    }

    pub(super) fn blank_form() -> GoalsFormDto {
        GoalsFormDto {
            spending_base_year: DEFAULT_SPENDING_BASE_YEAR.to_string(),
            ..GoalsFormDto::default()
        }
    }

    fn s<T: ToString>(v: Option<T>) -> String {
        v.map(|x| x.to_string()).unwrap_or_default()
    }

    fn pct(v: Option<rust_decimal::Decimal>) -> String {
        s(v.map(|d| d.normalize()))
    }

    fn money(v: Option<Money>) -> String {
        s(v.map(|m| m.round_to_cents().as_decimal()))
    }

    pub(super) fn goals_to_form(g: &RetirementGoals) -> GoalsFormDto {
        GoalsFormDto {
            birth_year: s(g.birth_year),
            retirement_age_low: s(g.retirement_age.low),
            retirement_age_high: s(g.retirement_age.high),
            spending_low: money(g.target_monthly_spending.low),
            spending_high: money(g.target_monthly_spending.high),
            spending_base_year: s(g.spending_base_year),
            inflation_pct: pct(g.inflation_pct),
            return_low_pct: pct(g.nominal_return_pct.low),
            return_high_pct: pct(g.nominal_return_pct.high),
            withdrawal_low_pct: pct(g.withdrawal_rate_pct.low),
            withdrawal_high_pct: pct(g.withdrawal_rate_pct.high),
            tax_rate_pct: pct(g.retirement_tax_rate_pct),
            match_text: g.employer_match.text.clone().unwrap_or_default(),
            match_pct: pct(g.employer_match.match_pct),
            match_cap_pct: pct(g.employer_match.cap_pct),
            include_social_security: g.social_security.include,
            social_security_monthly: money(g.social_security.monthly),
            include_pension: g.pension.include,
            pension_monthly: money(g.pension.monthly),
            include_partner_income: g.partner_income.include,
            partner_income_monthly: money(g.partner_income.monthly),
            target_allocation: g.target_allocation.clone().unwrap_or_default(),
            standing_rules: g.standing_rules.clone().unwrap_or_default(),
        }
    }

    /// Parse the form (blank = not set). `validate()` runs in the service.
    pub(super) fn form_to_goals(
        user_id: UserId,
        f: &GoalsFormDto,
        now: DateTime<Utc>,
    ) -> Result<RetirementGoals, ValidationError> {
        let dec = parse_optional_decimal;
        Ok(RetirementGoals {
            user_id,
            birth_year: parse_optional_int("birth_year", &f.birth_year)?,
            retirement_age: OptionalRange::new(
                parse_optional_int("retirement_age", &f.retirement_age_low)?,
                parse_optional_int("retirement_age", &f.retirement_age_high)?,
            ),
            target_monthly_spending: OptionalRange::new(
                parse_optional_money("target_monthly_spending", &f.spending_low)?,
                parse_optional_money("target_monthly_spending", &f.spending_high)?,
            ),
            spending_base_year: parse_optional_int("spending_base_year", &f.spending_base_year)?,
            inflation_pct: dec("inflation_pct", &f.inflation_pct)?,
            nominal_return_pct: OptionalRange::new(
                dec("nominal_return_pct", &f.return_low_pct)?,
                dec("nominal_return_pct", &f.return_high_pct)?,
            ),
            withdrawal_rate_pct: OptionalRange::new(
                dec("withdrawal_rate_pct", &f.withdrawal_low_pct)?,
                dec("withdrawal_rate_pct", &f.withdrawal_high_pct)?,
            ),
            retirement_tax_rate_pct: dec("retirement_tax_rate_pct", &f.tax_rate_pct)?,
            employer_match: EmployerMatch {
                text: optional_text(&f.match_text),
                match_pct: dec("employer_match_pct", &f.match_pct)?,
                cap_pct: dec("employer_match_cap_pct", &f.match_cap_pct)?,
            },
            social_security: OtherIncome {
                include: f.include_social_security,
                monthly: parse_optional_money(
                    "social_security_monthly",
                    &f.social_security_monthly,
                )?,
            },
            pension: OtherIncome {
                include: f.include_pension,
                monthly: parse_optional_money("pension_monthly", &f.pension_monthly)?,
            },
            partner_income: OtherIncome {
                include: f.include_partner_income,
                monthly: parse_optional_money("partner_income_monthly", &f.partner_income_monthly)?,
            },
            target_allocation: optional_text(&f.target_allocation),
            standing_rules: optional_text(&f.standing_rules),
            created_at: now,
            updated_at: now,
        })
    }

    pub(super) fn form_to_profile(
        f: &AccountProfileFormDto,
    ) -> Result<ProfileInput, ValidationError> {
        Ok(ProfileInput {
            account_id: AccountId::new(f.account_id),
            kind: InvestmentAccountKind::parse_optional(&f.kind)?,
            access_age: parse_optional_decimal("access_age", &f.access_age)?,
            rule_of_55_eligible: f.rule_of_55_eligible,
            notes: optional_text(&f.notes),
        })
    }

    pub(super) fn row_to_dto(r: InvestmentAccountRow) -> AccountProfileRowDto {
        let p = r.profile.as_ref();
        AccountProfileRowDto {
            label: r.label,
            account_id: r.account.as_ref().map(|a| a.id.value()),
            holdings: r.holdings,
            kind: p
                .and_then(|p| p.kind)
                .map(|k| k.code().to_owned())
                .unwrap_or_default(),
            access_age: pct(p.and_then(|p| p.access_age)),
            rule_of_55_eligible: p.and_then(|p| p.rule_of_55_eligible),
            notes: p.and_then(|p| p.notes.clone()).unwrap_or_default(),
            saved: p.is_some(),
        }
    }

    pub(super) fn kind_options() -> Vec<KindOptionDto> {
        InvestmentAccountKind::ALL
            .into_iter()
            .map(|k| KindOptionDto {
                code: k.code().to_owned(),
                label: k.label().to_owned(),
            })
            .collect()
    }

    fn month_label(ym: YearMonth) -> String {
        const NAMES: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let idx = usize::try_from(ym.month.saturating_sub(1)).unwrap_or(0);
        format!("{} {}", NAMES.get(idx).copied().unwrap_or("?"), ym.year)
    }

    pub(super) fn cash_flow_to_dto(cf: &LedgerCashFlow) -> CashFlowDto {
        CashFlowDto {
            window: format!(
                "{} – {}",
                month_label(cf.window.first),
                month_label(cf.window.last)
            ),
            months_observed: cf.months_observed,
            avg_monthly_income: cf.avg_monthly_income.map(|m| m.as_decimal().to_string()),
            avg_monthly_spending: cf.avg_monthly_spending.map(|m| m.as_decimal().to_string()),
            savings_rate_pct: cf.savings_rate.map(|r| {
                (r * rust_decimal::Decimal::from(100))
                    .round_dp(1)
                    .to_string()
            }),
        }
    }

    pub(super) fn snapshot_status(rows: &[AccountValueSnapshot]) -> SnapshotStatusDto {
        let mut per_day: BTreeMap<chrono::NaiveDate, usize> = BTreeMap::new();
        for r in rows {
            *per_day.entry(r.snapshot_date).or_insert(0) += 1;
        }
        let last = per_day.iter().next_back();
        SnapshotStatusDto {
            last_date: last.map(|(d, _)| d.to_string()),
            accounts_on_last_date: last.map_or(0, |(_, n)| *n),
            days_in_last_30: per_day.len(),
        }
    }

    #[cfg(test)]
    mod tests {
        #![allow(clippy::unwrap_used)]

        use super::*;

        #[test]
        fn a_blank_form_parses_to_an_empty_profile_with_the_base_year() {
            let now = Utc::now();
            let g = form_to_goals(UserId::generate(), &blank_form(), now).unwrap();
            assert_eq!(g.spending_base_year, Some(DEFAULT_SPENDING_BASE_YEAR));
            assert!(g.withdrawal_rate_pct.is_empty() && g.birth_year.is_none());
        }

        #[test]
        fn the_form_round_trips_through_the_domain() {
            let form = GoalsFormDto {
                birth_year: "1985".to_owned(),
                retirement_age_low: "50".to_owned(),
                retirement_age_high: "55".to_owned(),
                spending_low: "8000.00".to_owned(),
                spending_high: "10000.00".to_owned(),
                withdrawal_low_pct: "5".to_owned(),
                withdrawal_high_pct: "6".to_owned(),
                include_pension: Some(false),
                standing_rules: "Never touch the buffer.".to_owned(),
                ..blank_form()
            };
            let g = form_to_goals(UserId::generate(), &form, Utc::now()).unwrap();
            assert_eq!(goals_to_form(&g), form);
        }

        #[test]
        fn a_bad_number_names_its_field() {
            let form = GoalsFormDto {
                withdrawal_low_pct: "five".to_owned(),
                ..blank_form()
            };
            let err = form_to_goals(UserId::generate(), &form, Utc::now()).unwrap_err();
            assert!(err.to_string().contains("withdrawal_rate_pct"), "{err}");
        }
    }
}
