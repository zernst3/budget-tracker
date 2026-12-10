//! Use-case orchestration for the budget tracker.
//!
//! Wires domain operations together: the month lifecycle + lazy idempotent
//! init (`BUDGET-IDEMPOTENT-MONTH-INIT-1`), the rolling Other balance
//! (`BUDGET-ROLLOVER-INTEGRITY-1`), funds + large purchases
//! (`BUDGET-FUND-EARMARK-1`), income (per-paycheck built, smoothed stubbed),
//! and Plaid sync. Depends only on `budget-domain`. Invoked directly by the
//! Dioxus server functions (`D1`: server functions -> services -> repositories).
//!
//! Services land in build step 3+ (see `.build-progress.md`).

pub mod account_snapshots;
pub mod amazon_email;
pub mod auth;
pub mod carryover;
pub mod config;
pub mod csv_import;
pub mod deficit_financing;
pub mod error;
pub mod expected_expense;
pub mod fund;
pub mod historical_backfill;
pub mod income;
pub mod ledger_cash_flow;
pub mod month_lifecycle;
pub mod onboarding;
pub mod plaid_sync;
pub mod portfolio_drip;
pub mod portfolio_review;
pub mod portfolio_snapshot;
pub mod retirement;
pub mod retirement_projection;
pub mod triage;

pub use account_snapshots::{AccountSnapshotService, SnapshotOutcome, home_date};
pub use auth::{AuthService, CodeDelivery, LoginCodeService};
pub use carryover::{CarryoverService, RowChange, row_net_contribution};
pub use config::DeficitFinancingConfig;
pub use csv_import::{
    BankCsvParseReport, CsvImportService, CsvImportSummary, ParsedBankRow, compute_csv_dedup_key,
    extract_bank_csv_ending_balance, parse_bank_csv, sanitize_csv_for_archive,
    strip_sensitive_account_info,
};
pub use deficit_financing::{DeficitFinancingOffer, DeficitFinancingService};
pub use error::ServiceError;
pub use expected_expense::ExpectedExpenseService;
pub use fund::{BufferHealth, FundService, LargePurchaseResolution};
pub use historical_backfill::{
    AnnualActualsReport, AnnualCategoryActual, HistoricalEntry, ParsedHistoricalMonth,
    compute_annual_actuals_report, normalize_historical_category_name, parse_monthly_sheet_tsv,
    parse_sheet_money,
};
pub use income::{
    ConfigDrivenIncomeExpectation, FixedExpectation, IncomeExpectation, IncomeSurplusRouter,
    IncomeSurplusRouting, SemimonthlyFixedExpectation, UnwiredIncomeStub,
};
pub use ledger_cash_flow::trailing_ledger_cash_flow;
pub use month_lifecycle::{MonthLifecycleService, net_leftover};
pub use onboarding::{
    BufferOpeningBalance, CategoryOpeningCharge, OnboardingInput, OnboardingReport,
    OnboardingService, opening_charge_id, opening_other_id,
};
pub use plaid_sync::PlaidSyncService;
pub use portfolio_drip::config::DripConfig;
pub use portfolio_drip::{
    ComputedApplication, DripCatchUpResult, DripCatchUpService, PayDatePriceSource,
    compute_accretion, provenance_for,
};
pub use portfolio_review::GeneratePortfolioReview;
pub use portfolio_review::reconcile::{MONEY_BAND, PERCENT_TOLERANCE, ReconcileResult, reconcile};
pub use portfolio_snapshot::{assemble_snapshot, assemble_snapshot_with_drip, price_position};
pub use retirement::{
    InvestmentAccountRow, ProfileInput, RetirementGoalsService, investment_account_rows,
};
pub use retirement_projection::{
    LedgerRepos, RetirementProjectionReport, build_report, retirement_projection,
};
pub use triage::{PendingTransaction, Treatment, TriageInput, TriageOutcome, TriageService};
