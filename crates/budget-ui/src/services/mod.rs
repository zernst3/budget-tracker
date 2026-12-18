//! Server-function wrappers (`RUST-DIOXUS-9`).
//!
//! Each `#[server]` function compiles to a client-side call (serialized over the
//! wire) AND a server-side handler from one definition; the server body runs in
//! this process and may call the app-services layer directly. A separately
//! maintained REST/RPC client crate is forbidden (`RUST-DIOXUS-9`, `D1`).
//!
//! Phase B0 ships a single trivial example: [`health`]. It returns a health
//! string and touches nothing dangerous (no DB, no auth, no Plaid). Data-bearing
//! server functions land in later phases and MUST take the `AuthedUser`
//! extractor before any handler logic (`BUDGET-AUTH-GATE-1`); `health` is the
//! deliberate exception (an unauthenticated liveness probe that returns no user
//! data).
//!
//! Phase B4 adds the `ensure_month` lazy-init server function.

pub mod amazon_emails;
pub mod annual_actuals;
pub mod assistant;
pub mod auth;
pub mod backup;
pub mod budget_settings;
pub mod cash_flow;
pub mod csv_import;
pub mod data_export;
pub mod data_source;
mod health;
pub mod ledger;
pub mod ledger_edit;
pub mod model_tiers;
pub mod month_view;
pub mod passkey;
pub mod plaid_vault_sync;
pub mod portfolio_assistant;
pub mod portfolio_csv;
pub mod portfolio_intake;
pub mod portfolio_payroll;
pub mod portfolio_review;
pub mod retirement_goals;
pub mod retirement_projections;
#[cfg(feature = "server")]
mod retirement_projections_format;
pub mod signin;
pub mod split_hold;
pub mod triage;

// The AuthedUser gate (`BUDGET-AUTH-GATE-1`) is server-only: it extracts the
// session + server state and loads the user. Its types are referenced only from
// `#[server]` bodies, which the macro strips on the wasm client target.
#[cfg(feature = "server")]
pub mod gate;
// The pre-sync Plaid refresh (server-only, used by `sync_plaid_vault_accounts`).
#[cfg(feature = "server")]
pub mod plaid_freshness;

pub use assistant::{
    AssistantConfirmResultDto, AssistantProposalDto, BudgetActionDto, PendingPlaceholderItemDto,
    confirm_budget_action, propose_budget_action,
};
pub use auth::{current_user, is_unauthorized_error, local_login, local_login_available, logout};
pub use backup::{
    BackupFileDto, BackupStatusDto, ManualBackupResultDto, get_backup_status, trigger_manual_backup,
};
pub use budget_settings::{
    AddCategoryRequest, BudgetCategorySettingDto, BudgetSettingsDto, BudgetVersionSummaryDto,
    IncomeSettingDto, StartNewBudgetRequest, UpdateCategorySettingRequest, add_category,
    get_budget_settings, restore_category, retire_category, save_category_setting,
    save_monthly_income, start_new_budget_version,
};
pub use cash_flow::{
    AfterPendingDto, CashAccountDto, CashFlowDto, CashTotalsDto, FlowLineDto, FlowTxnDto,
    get_cash_flow,
};
pub use csv_import::{CsvScanResultDto, UploadedCsvFileDto, scan_bank_csv_folder, upload_bank_csv};
pub use data_export::{BACKUP_XLSX_PATH, download_backup_xlsx};
pub use data_source::{DataSourceModesDto, get_data_source_modes, set_data_source_modes};
pub use health::health;
pub use ledger::{
    DayLedgerDto, EnvelopeCategoryDto, EnvelopeSummaryDto, LedgerTransactionDto, MonthLedgerDto,
    get_envelope_summary, get_month_ledger,
};
pub use ledger_edit::{
    InlineEditRequest, InlineEditResult, delete_ledger_transaction, set_transaction_transfer,
    update_transaction_inline,
};
pub use month_view::ensure_month;
pub use passkey::{
    PasskeySummaryDto, finish_passkey_authentication, finish_passkey_registration, list_passkeys,
    start_passkey_authentication, start_passkey_registration,
};
pub use plaid_vault_sync::{
    PlaidVaultStatusDto, PlaidVaultSyncResultDto, plaid_vault_sync_status,
    sync_plaid_vault_accounts,
};
pub use portfolio_assistant::{
    PortfolioActionDto, PortfolioAssistantConfirmDto, PortfolioAssistantProposalDto,
    confirm_portfolio_action, propose_portfolio_action,
};
pub use portfolio_intake::{
    ApplyTradeResultDto, BaselineDiffRowDto, BaselineProposalDto, PortfolioBatchUploadResultDto,
    TradeActionPreviewDto, TradeProposalDto, UploadedPortfolioCsvDto, apply_trade_confirmation,
    propose_account_baseline, propose_trade_confirmation, upload_portfolio_csv_batch,
};
pub use portfolio_payroll::{
    AccountConfigUpdateDto, ApplyPayrollResultDto, BrokerageConnectionDto,
    PayrollContributionSettingDto, ReauthStartDto, apply_pending_payroll_contributions,
    get_brokerage_connections, get_payroll_contribution_settings,
    save_payroll_contribution_setting, save_portfolio_account_configs, start_brokerage_reauth,
};
pub use portfolio_review::{
    AccountSummaryRowDto, AddPositionDto, CashBalanceDto, ClaimDto, NetWorthDto,
    PORTFOLIO_REVIEW_DISCLAIMER, PortfolioCsvScanDto, PortfolioSnapshotDto, PositionDto,
    PricedPositionDto, RecommendationDto, ReviewResultDto, ReviewTerminalStateDto,
    ValidationBadgeDto, add_position, delete_position, edit_position, list_cash_balances,
    list_positions, portfolio_snapshot, run_review, scan_portfolio_csv_folder,
    set_account_drip_enabled, upsert_cash_balance,
};
pub use signin::{CodeEmail, SecondStep, finish_signin, send_login_code, start_password_signin};
pub use split_hold::{
    HeldBalanceDto, HeldRowDto, hold_transaction, list_held_balances, split_transaction,
    undo_split_or_hold,
};
pub use triage::{
    AutoFillTriageResultDto, FundDto, OpenPendingChargeDto, PastePendingResultDto, PendingRowDto,
    PullResultDto, RecentlyTriagedDto, TreatmentDto, TriageRequestDto, TriageResultDto,
    TriageSuggestionDto, get_pending_inbox, import_pasted_pending, list_funds,
    list_open_pending_charges, list_pre_plaid_pending_charges, list_recently_triaged, pull,
    remove_pre_plaid_pending_charge, suggest_pending_triage, triage_transaction,
    undo_triage_transaction,
};
