//! Per-user data-source modes — which system is the single source of truth for
//! the ledger (banking transactions) and for the portfolio (balances + holdings).
//!
//! Persisted on the `users` row (migration m0015, `users.ledger_plaid_mode` /
//! `users.portfolio_plaid_mode`) and read through
//! [`crate::repositories::DataSourceModeRepository`].
//!
//! - **CSV / Local mode** (`false`, the default): CSV uploads, Paste Pending,
//!   manual pending-charge matching in `/pending` triage, and manual deletion of
//!   `Pending` rows are the workflow.
//! - **Plaid mode** (`true`): whatever Plaid returns is authoritative. Plaid sync
//!   upserts balances / holdings / transactions (`drop_superseded_pending` handles
//!   pending -> settled automatically), and the CSV override workarounds are hidden
//!   in the UI AND rejected by the server so local edits never fight Plaid.

use serde::{Deserialize, Serialize};

/// The two independent data-source switches for one user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataSourceModes {
    /// `true` = Plaid is the source of truth for banking transactions on the
    /// ledger / `/pending`; `false` = CSV / Local mode.
    pub ledger_plaid: bool,
    /// `true` = Plaid is the source of truth for investment balances + holdings on
    /// `/portfolio` (for every account Plaid actually syncs); `false` = CSV /
    /// estimation for every account.
    pub portfolio_plaid: bool,
}

impl DataSourceModes {
    /// CSV-only workarounds (CSV upload, Paste Pending, manual pending matching,
    /// manual pending deletion) are allowed on the ledger only in CSV mode.
    #[must_use]
    pub const fn ledger_csv_workarounds_allowed(self) -> bool {
        !self.ledger_plaid
    }

    /// Whether a portfolio account Plaid has marked `api_managed` should actually
    /// be treated as API-managed right now. With portfolio Plaid mode OFF every
    /// account falls back to CSV / estimation without the stored per-account mark
    /// being destroyed, so flipping the mode back on is lossless.
    #[must_use]
    pub const fn effective_api_managed(self, stored_api_managed: bool) -> bool {
        self.portfolio_plaid && stored_api_managed
    }
}

#[cfg(test)]
mod tests {
    use super::DataSourceModes;

    #[test]
    fn default_is_csv_mode_everywhere() {
        let modes = DataSourceModes::default();
        assert!(!modes.ledger_plaid);
        assert!(!modes.portfolio_plaid);
        assert!(modes.ledger_csv_workarounds_allowed());
    }

    #[test]
    fn ledger_plaid_mode_disables_csv_workarounds() {
        let modes = DataSourceModes {
            ledger_plaid: true,
            portfolio_plaid: false,
        };
        assert!(!modes.ledger_csv_workarounds_allowed());
    }

    #[test]
    fn effective_api_managed_requires_portfolio_plaid_mode() {
        let off = DataSourceModes::default();
        assert!(!off.effective_api_managed(true));
        assert!(!off.effective_api_managed(false));

        let on = DataSourceModes {
            ledger_plaid: false,
            portfolio_plaid: true,
        };
        assert!(on.effective_api_managed(true));
        assert!(!on.effective_api_managed(false));
    }
}
