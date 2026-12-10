//! Server state for the "Retirement goals" section of `/account` and the daily
//! account snapshot (`docs/PORTFOLIO_REVIEW_REDESIGN.md` stages 1–2).
//!
//! Mounted for every server, independent of the portfolio state: the goals
//! form works whether or not the AI review is configured. Each repository gets
//! its own pool handle, as everywhere in this crate (the `SeaORM` `mock`
//! feature makes `DatabaseConnection` non-`Clone` in tests). Every pool keeps
//! no idle connection (`build_router`'s `connect`), so none of this keeps the
//! database awake.

use std::sync::Arc;

use dioxus::prelude::ServerFnError;
use sea_orm::DatabaseConnection;

use budget_app_services::{AccountSnapshotService, RetirementGoalsService};
use budget_domain::account_snapshot::AccountSnapshotRepository;
use budget_infrastructure::{
    ManualPositionSource, PostgresAccountSnapshotRepository,
    PostgresInvestmentAccountProfileRepository, PostgresPlaidItemRepository,
    PostgresRetirementGoalsRepository,
};

/// The goals / profile use cases and the once-a-day snapshot recorder.
#[derive(Clone)]
pub struct RetirementState {
    /// Goals and account profiles.
    pub goals: Arc<RetirementGoalsService>,
    /// The once-a-day account snapshot (its in-memory guard lives here, so it
    /// is shared by every request).
    pub snapshots: Arc<AccountSnapshotService>,
    /// Read side of the snapshots, for the card's "last saved" line.
    pub snapshot_reads: Arc<dyn AccountSnapshotRepository>,
}

/// The pool handles [`RetirementState::from_connections`] needs, one per
/// repository.
pub struct RetirementConnections {
    /// `retirement_goals`.
    pub goals: DatabaseConnection,
    /// `investment_account_profiles`.
    pub profiles: DatabaseConnection,
    /// `accounts` for the goals service.
    pub goals_accounts: DatabaseConnection,
    /// `positions`.
    pub positions: DatabaseConnection,
    /// `account_value_snapshots` (writes).
    pub snapshots: DatabaseConnection,
    /// `account_value_snapshots` (reads).
    pub snapshot_reads: DatabaseConnection,
    /// `accounts` for the snapshot's label → account link.
    pub snapshot_accounts: DatabaseConnection,
}

impl RetirementState {
    /// Wire the services over their connections.
    #[must_use]
    pub fn from_connections(c: RetirementConnections) -> Self {
        let goals = RetirementGoalsService::new(
            Arc::new(PostgresRetirementGoalsRepository::new(c.goals)),
            Arc::new(PostgresInvestmentAccountProfileRepository::new(c.profiles)),
            Arc::new(PostgresPlaidItemRepository::new(c.goals_accounts)),
            Arc::new(ManualPositionSource::new(c.positions)),
        );
        let snapshots = AccountSnapshotService::new(
            Arc::new(PostgresAccountSnapshotRepository::new(c.snapshots)),
            Arc::new(PostgresPlaidItemRepository::new(c.snapshot_accounts)),
        );
        Self {
            goals: Arc::new(goals),
            snapshots: Arc::new(snapshots),
            snapshot_reads: Arc::new(PostgresAccountSnapshotRepository::new(c.snapshot_reads)),
        }
    }

    /// Extract the state, or a 503 when this server did not mount it.
    ///
    /// # Errors
    /// HTTP 503 when the extension is absent.
    pub async fn extract() -> Result<Self, ServerFnError> {
        Self::try_extract()
            .await
            .ok_or_else(|| ServerFnError::ServerError {
                message: "retirement goals are unavailable on this server".to_owned(),
                code: 503,
                details: None,
            })
    }

    /// Extract the state, `None` when not mounted (isolated integration tests
    /// mount only the states they exercise).
    pub async fn try_extract() -> Option<Self> {
        use dioxus::fullstack::FullstackContext;
        use dioxus::fullstack::axum::Extension;

        FullstackContext::extract::<Extension<Self>, _>()
            .await
            .ok()
            .map(|Extension(state)| state)
    }
}
