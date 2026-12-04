//! Page-level views (`RUST-DIOXUS-1`): one component per route. Views compose
//! primitives from [`crate::components`]; primitives never compose views.

mod account;
mod assistant_panel;
mod budget_settings_panel;
mod ledger;
mod login;
mod pending;
mod portfolio_review;

pub use account::AccountView;
pub use assistant_panel::BudgetAssistantPanel;
pub use budget_settings_panel::BudgetSettingsPanel;
pub use ledger::LedgerView;
pub use login::Login;
pub use pending::PendingView;
pub use portfolio_review::PortfolioReviewView;
