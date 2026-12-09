//! Ledger / Portfolio data-source switch (migration m0015).
//!
//! A two-option segmented control: **CSV / Local** vs **Plaid**. The parent owns
//! the modes resource and passes the current value down, so every affordance on
//! the page (CSV import, Paste Pending, pending-charge matching, manual deletes,
//! Sync Plaid) reads the same flag (`ARCH-SERVER-AUTHZ-1`: the server enforces the
//! rule; the UI only hides the dead ends, `PROC-HIDE-DEAD-END-1`).

use dioxus::prelude::*;

use crate::services::{DataSourceModesDto, set_data_source_modes};

/// Which surface this switch controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataSourceSurface {
    /// Banking transactions on `/pending` and `/ledger`.
    Ledger,
    /// Investment balances and holdings on `/portfolio`.
    Portfolio,
}

impl DataSourceSurface {
    const fn label(self) -> &'static str {
        match self {
            Self::Ledger => "Ledger data source",
            Self::Portfolio => "Portfolio data source",
        }
    }

    const fn is_plaid(self, modes: DataSourceModesDto) -> bool {
        match self {
            Self::Ledger => modes.ledger_plaid,
            Self::Portfolio => modes.portfolio_plaid,
        }
    }

    const fn with_plaid(self, mut modes: DataSourceModesDto, plaid: bool) -> DataSourceModesDto {
        match self {
            Self::Ledger => modes.ledger_plaid = plaid,
            Self::Portfolio => modes.portfolio_plaid = plaid,
        }
        modes
    }

    const fn explain(self, plaid: bool) -> &'static str {
        match (self, plaid) {
            (Self::Ledger, false) => {
                "CSV / Local: import bank CSVs, Paste Pending, and match each closed charge to its pending charge here."
            }
            (Self::Ledger, true) => {
                "Plaid: Sync Plaid is the source of truth; pending charges settle automatically and CSV workarounds are hidden."
            }
            (Self::Portfolio, false) => {
                "CSV / Estimation: brokerage CSV uploads, DRIP, and payroll estimation drive every account."
            }
            (Self::Portfolio, true) => {
                "Plaid: accounts Plaid syncs are read-only here; accounts Plaid doesn't cover stay on CSV / estimation."
            }
        }
    }
}

/// The segmented CSV / Plaid switch for one surface.
#[component]
pub fn DataSourceToggle(
    surface: DataSourceSurface,
    /// The current modes (`None` while loading).
    modes: Option<DataSourceModesDto>,
    /// Fired with the saved modes after a successful switch.
    on_changed: EventHandler<DataSourceModesDto>,
) -> Element {
    let mut saving = use_signal(|| false);
    let mut error: Signal<Option<String>> = use_signal(|| None);

    let Some(current) = modes else {
        return rsx! {
            div { class: "data-source-toggle",
                span { class: "data-source-toggle__label", "{surface.label()}" }
                span { class: "text-muted", "Loading…" }
            }
        };
    };
    let is_plaid = surface.is_plaid(current);

    let mut choose = move |plaid: bool| {
        if *saving.read() || plaid == is_plaid {
            return;
        }
        saving.set(true);
        error.set(None);
        let next = surface.with_plaid(current, plaid);
        spawn(async move {
            match set_data_source_modes(next).await {
                Ok(saved) => on_changed.call(saved),
                Err(e) => error.set(Some(format!("Could not switch data source: {e}"))),
            }
            saving.set(false);
        });
    };

    rsx! {
        div { class: "data-source-toggle", role: "group", aria_label: "{surface.label()}",
            span { class: "data-source-toggle__label", "{surface.label()}" }
            div { class: "data-source-toggle__options",
                button {
                    r#type: "button",
                    class: if is_plaid { "data-source-toggle__opt" } else { "data-source-toggle__opt data-source-toggle__opt--active" },
                    aria_pressed: "{!is_plaid}",
                    disabled: *saving.read(),
                    onclick: move |_| choose(false),
                    "CSV / Local"
                }
                button {
                    r#type: "button",
                    class: if is_plaid { "data-source-toggle__opt data-source-toggle__opt--active" } else { "data-source-toggle__opt" },
                    aria_pressed: "{is_plaid}",
                    disabled: *saving.read(),
                    onclick: move |_| choose(true),
                    "Plaid"
                }
            }
            span { class: "data-source-toggle__hint", "{surface.explain(is_plaid)}" }
            if let Some(msg) = error.read().clone() {
                span { class: "pull-status pull-status--err", role: "alert", "{msg}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_plaid_only_flips_its_own_surface() {
        let base = DataSourceModesDto {
            ledger_plaid: false,
            portfolio_plaid: true,
        };
        let ledger_on = DataSourceSurface::Ledger.with_plaid(base, true);
        assert!(ledger_on.ledger_plaid && ledger_on.portfolio_plaid);
        let portfolio_off = DataSourceSurface::Portfolio.with_plaid(base, false);
        assert!(!portfolio_off.ledger_plaid && !portfolio_off.portfolio_plaid);
        assert!(DataSourceSurface::Portfolio.is_plaid(base));
        assert!(!DataSourceSurface::Ledger.is_plaid(base));
    }
}
