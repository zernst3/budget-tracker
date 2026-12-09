//! Ledger / Portfolio data-source mode switches (`BUDGET-AUTH-GATE-1`,
//! migration m0015).
//!
//! Two per-user switches pick the single source of truth for each surface:
//!   - **Ledger** (`/pending`, `/ledger`): CSV / Local mode (default) vs Plaid.
//!   - **Portfolio** (`/portfolio`): CSV / estimation (default) vs Plaid.
//!
//! In Plaid mode the CSV override workarounds are hidden in the UI AND rejected
//! here on the server (HTTP 409) so local edits never fight Plaid
//! (`PROC-HIDE-DEAD-END-1`, `ARCH-SERVER-AUTHZ-1`: the UI reads these flags, it
//! never recomputes the rule).

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// Wire shape of the two switches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataSourceModesDto {
    /// `true` = Plaid is the source of truth for banking transactions.
    pub ledger_plaid: bool,
    /// `true` = Plaid is the source of truth for investment balances + holdings.
    pub portfolio_plaid: bool,
}

impl From<budget_domain::DataSourceModes> for DataSourceModesDto {
    fn from(m: budget_domain::DataSourceModes) -> Self {
        Self {
            ledger_plaid: m.ledger_plaid,
            portfolio_plaid: m.portfolio_plaid,
        }
    }
}

impl From<DataSourceModesDto> for budget_domain::DataSourceModes {
    fn from(d: DataSourceModesDto) -> Self {
        Self {
            ledger_plaid: d.ledger_plaid,
            portfolio_plaid: d.portfolio_plaid,
        }
    }
}

/// Read the authenticated user's data-source modes.
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn get_data_source_modes() -> Result<DataSourceModesDto, ServerFnError> {
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    Ok(load_modes(user.id()).await?.into())
}

/// Persist the authenticated user's data-source modes and return them.
///
/// # Errors
/// HTTP 401 without a valid session; HTTP 503 when the modes store is not
/// mounted; HTTP 500 on persistence failure.
#[allow(clippy::unused_async)]
#[server]
pub async fn set_data_source_modes(
    modes: DataSourceModesDto,
) -> Result<DataSourceModesDto, ServerFnError> {
    use crate::server_state::DataSourceState;
    use crate::services::gate::require_authed_user;

    let user = require_authed_user().await?;
    let Some(state) = DataSourceState::try_extract().await else {
        return Err(ServerFnError::ServerError {
            message: "data-source mode settings are unavailable on this server".to_owned(),
            code: 503,
            details: None,
        });
    };
    state
        .modes
        .set(user.id(), modes.into())
        .await
        .map_err(|e| ServerFnError::ServerError {
            message: format!("failed to save data-source modes: {e}"),
            code: 500,
            details: None,
        })?;
    Ok(load_modes(user.id()).await?.into())
}

/// Load `user_id`'s modes (server-only helper used by every gated server fn).
///
/// When the modes store is not mounted (isolated integration tests mount only the
/// states they exercise) this returns the default CSV / Local modes, i.e. exactly
/// the pre-m0015 behavior. A mounted store that FAILS is an error, never a silent
/// default, so a database fault cannot quietly re-enable CSV workarounds in Plaid
/// mode.
///
/// # Errors
/// HTTP 500 when the mounted store fails to read the user's modes.
#[cfg(feature = "server")]
pub(crate) async fn load_modes(
    user_id: budget_domain::ids::UserId,
) -> Result<budget_domain::DataSourceModes, ServerFnError> {
    use crate::server_state::DataSourceState;

    let Some(state) = DataSourceState::try_extract().await else {
        return Ok(budget_domain::DataSourceModes::default());
    };
    state
        .modes
        .get(user_id)
        .await
        .map_err(|e| ServerFnError::ServerError {
            message: format!("failed to read data-source modes: {e}"),
            code: 500,
            details: None,
        })
}

/// The date the Ledger was last switched to Plaid (`None` before the first
/// switch, or when no data-source store is mounted). Plaid transactions dated
/// before it are skipped (`docs/PLAID_SYNC_DESIGN.md` §2.7).
///
/// # Errors
/// HTTP 500 when the mounted store fails to read it.
#[cfg(feature = "server")]
pub(crate) async fn load_ledger_plaid_since(
    user_id: budget_domain::ids::UserId,
) -> Result<Option<chrono::NaiveDate>, ServerFnError> {
    use crate::server_state::DataSourceState;

    let Some(state) = DataSourceState::try_extract().await else {
        return Ok(None);
    };
    state
        .modes
        .ledger_plaid_since(user_id)
        .await
        .map_err(|e| ServerFnError::ServerError {
            message: format!("failed to read the Ledger's Plaid cutover: {e}"),
            code: 500,
            details: None,
        })
}

/// Reject a CSV / Local-mode-only ledger action while Ledger Plaid mode is ON.
///
/// # Errors
/// HTTP 409 when Ledger Plaid mode is ON; HTTP 500 when the modes cannot be read.
#[cfg(feature = "server")]
pub(crate) async fn require_ledger_csv_mode(
    user_id: budget_domain::ids::UserId,
    action: &str,
) -> Result<(), ServerFnError> {
    let modes = load_modes(user_id).await?;
    if modes.ledger_csv_workarounds_allowed() {
        Ok(())
    } else {
        Err(plaid_mode_conflict(action))
    }
}

/// The HTTP 409 returned when a CSV-mode-only action is attempted in Plaid mode.
#[cfg(feature = "server")]
#[must_use]
pub(crate) fn plaid_mode_conflict(action: &str) -> ServerFnError {
    ServerFnError::ServerError {
        message: format!(
            "{action} is only available in CSV / Local mode; Ledger Plaid mode is on, so Plaid \
             is the source of truth. Switch the Ledger data source to CSV on /pending to use it."
        ),
        code: 409,
        details: None,
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;

    #[test]
    fn dto_round_trips_through_domain_modes() {
        let dto = DataSourceModesDto {
            ledger_plaid: true,
            portfolio_plaid: false,
        };
        let domain: budget_domain::DataSourceModes = dto.into();
        assert!(domain.ledger_plaid && !domain.portfolio_plaid);
        assert_eq!(DataSourceModesDto::from(domain), dto);
    }

    #[test]
    fn plaid_mode_conflict_is_a_409_naming_the_action() {
        let err = plaid_mode_conflict("Paste Pending");
        assert!(
            matches!(
                &err,
                ServerFnError::ServerError { code: 409, message, .. }
                    if message.contains("Paste Pending")
            ),
            "unexpected error shape: {err:?}"
        );
    }
}
