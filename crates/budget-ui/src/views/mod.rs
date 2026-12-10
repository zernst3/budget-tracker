//! Page-level views (`RUST-DIOXUS-1`): one component per route. Views compose
//! primitives from [`crate::components`]; primitives never compose views.

mod account;
mod amazon_email_reviews;
mod annual_actuals_card;
mod assistant_panel;
mod backup_card;
mod budget_settings_panel;
mod budget_version_card;
mod cash_flow;
mod csv_import_dialog;
mod data_source_toggle;
mod desktop;
mod held_money;
mod ledger;
mod login;
mod passkey_card;
mod paste_pending_dialog;
mod pending;
mod portfolio_intake_panel;
mod portfolio_review;
mod pre_plaid_pending;
mod retirement_accounts;
mod retirement_goals_card;
mod retirement_projections;
mod review_market_news;
mod split_hold;
mod spreadsheet_backup_card;

pub use account::AccountView;
pub use annual_actuals_card::AnnualActualsCard;
pub use assistant_panel::BudgetAssistantPanel;
pub use backup_card::BackupCard;
pub use budget_settings_panel::BudgetSettingsPanel;
pub use budget_version_card::BudgetVersionCard;
pub use cash_flow::CashFlowView;
pub use csv_import_dialog::CsvImportDialog;
pub use data_source_toggle::{DataSourceSurface, DataSourceToggle};
pub use desktop::DesktopView;
pub use ledger::LedgerView;
pub use login::Login;
pub use passkey_card::PasskeyCard;
pub use paste_pending_dialog::PastePendingDialog;
pub use pending::PendingView;
pub use portfolio_intake_panel::PortfolioIntakePanel;
pub use portfolio_review::PortfolioReviewView;
pub use retirement_goals_card::RetirementGoalsCard;
pub use spreadsheet_backup_card::SpreadsheetBackupCard;
