//! Ledger / Portfolio data-source switch (migration m0015).
//!
//! A two-option segmented control: **CSV / Local** vs **Plaid**. The parent owns
//! the modes resource and passes the current value down, so every affordance on
//! the page (CSV import, Paste Pending, pending-charge matching, manual deletes,
//! Sync Plaid) reads the same flag (`ARCH-SERVER-AUTHZ-1`: the server enforces the
//! rule; the UI only hides the dead ends, `PROC-HIDE-DEAD-END-1`).
//!
//! ## Confirm before switching
//!
//! A tap on the other option never switches by itself: it opens a
//! [`ConfirmDialog`] that says which source becomes the truth and which
//! workarounds appear or disappear. Only its Confirm button saves; Cancel, the
//! close square, Escape and a tap outside leave the mode as it was. The rule is
//! the pure [`on_option_tap`] / [`modes_to_save`] pair, so it is unit-tested
//! without a browser.

use dioxus::prelude::*;

use crate::components::ConfirmDialog;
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

/// What one tap on an option of the switch does. A tap never saves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapOutcome {
    /// Nothing: the option is already active, a save is in flight, or a
    /// confirm dialog is already open.
    Ignore,
    /// Open the confirm dialog for switching to this mode (`true` = Plaid).
    AskToConfirm(bool),
}

/// The pure rule for a tap on an option: `tapped_plaid` is the option tapped,
/// `current_plaid` the saved mode, and `blocked` whether a save is in flight or
/// a confirm dialog is already open.
#[must_use]
pub const fn on_option_tap(current_plaid: bool, tapped_plaid: bool, blocked: bool) -> TapOutcome {
    if blocked || tapped_plaid == current_plaid {
        TapOutcome::Ignore
    } else {
        TapOutcome::AskToConfirm(tapped_plaid)
    }
}

/// The modes to save when the user presses Confirm with `pending` (the mode the
/// open dialog offers) on `surface`. `None` (no dialog open) saves nothing.
#[must_use]
pub const fn modes_to_save(
    surface: DataSourceSurface,
    current: DataSourceModesDto,
    pending: Option<bool>,
) -> Option<DataSourceModesDto> {
    match pending {
        Some(plaid) => Some(surface.with_plaid(current, plaid)),
        None => None,
    }
}

/// The words in the confirm dialog for one direction of one surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchCopy {
    /// The dialog's title.
    pub title: &'static str,
    /// Which source becomes the truth.
    pub truth: &'static str,
    /// What appears after the switch.
    pub appears: &'static [&'static str],
    /// What disappears after the switch.
    pub disappears: &'static [&'static str],
    /// The confirm button's label.
    pub confirm_label: &'static str,
}

/// The ledger's CSV-mode workarounds (`DataSourceModes::ledger_csv_workarounds_allowed`).
const LEDGER_CSV_WORKAROUNDS: &[&str] = &[
    "Import Bank CSV, Paste Pending and Scan Folder on Pending",
    "Matching a closed charge to its pending charge by hand",
    "Deleting pending rows by hand on the Ledger",
];

/// What Plaid mode on the ledger shows instead.
const LEDGER_PLAID_TOOLS: &[&str] = &[
    "Sync Plaid on Pending",
    "A list of charges from before the switch that are still waiting",
];

impl DataSourceSurface {
    /// The confirm dialog's words for switching this surface to Plaid
    /// (`to_plaid`) or back to CSV.
    #[must_use]
    pub const fn switch_copy(self, to_plaid: bool) -> SwitchCopy {
        match (self, to_plaid) {
            (Self::Ledger, true) => SwitchCopy {
                title: "Switch the Ledger to Plaid?",
                truth: "Plaid becomes the source of truth for your bank transactions. Sync Plaid pulls them in, and when a pending charge settles, the settled charge replaces it automatically.",
                appears: LEDGER_PLAID_TOOLS,
                disappears: LEDGER_CSV_WORKAROUNDS,
                confirm_label: "Switch to Plaid",
            },
            (Self::Ledger, false) => SwitchCopy {
                title: "Switch the Ledger to CSV / Local?",
                truth: "Your bank CSVs and the charges you paste become the source of truth for your bank transactions. Plaid no longer updates them.",
                appears: LEDGER_CSV_WORKAROUNDS,
                disappears: LEDGER_PLAID_TOOLS,
                confirm_label: "Switch to CSV / Local",
            },
            (Self::Portfolio, true) => SwitchCopy {
                title: "Switch the Portfolio to Plaid?",
                truth: "Plaid becomes the source of truth for every account it syncs: their balances and holdings become read-only here. Accounts Plaid does not cover stay on CSV / estimation.",
                appears: &["Sync Plaid (once Plaid is set up)"],
                disappears: &[
                    "Brokerage CSV uploads, DRIP and payroll estimation for the accounts Plaid syncs",
                ],
                confirm_label: "Switch to Plaid",
            },
            (Self::Portfolio, false) => SwitchCopy {
                title: "Switch the Portfolio to CSV / Estimation?",
                truth: "Brokerage CSV uploads, DRIP and payroll estimation become the source of truth for every account, including the ones Plaid syncs.",
                appears: &["Brokerage CSV uploads, DRIP and payroll estimation for every account"],
                disappears: &["Sync Plaid"],
                confirm_label: "Switch to CSV / Estimation",
            },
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
    // The mode the open confirm dialog offers (`None` = no dialog).
    let mut pending: Signal<Option<bool>> = use_signal(|| None);

    let Some(current) = modes else {
        return rsx! {
            div { class: "data-source-toggle",
                span { class: "data-source-toggle__label", "{surface.label()}" }
                span { class: "text-muted", "Loading…" }
            }
        };
    };
    let is_plaid = surface.is_plaid(current);

    // A tap only opens the confirm dialog; it never saves (`on_option_tap`).
    let mut choose = move |plaid: bool| {
        let blocked = *saving.peek() || pending.peek().is_some();
        if let TapOutcome::AskToConfirm(target) = on_option_tap(is_plaid, plaid, blocked) {
            error.set(None);
            pending.set(Some(target));
        }
    };

    // Confirm is the only path that saves.
    let confirm = move |()| {
        if *saving.peek() {
            return;
        }
        let Some(next) = modes_to_save(surface, current, *pending.peek()) else {
            return;
        };
        saving.set(true);
        error.set(None);
        spawn(async move {
            match set_data_source_modes(next).await {
                Ok(saved) => {
                    pending.set(None);
                    on_changed.call(saved);
                }
                Err(e) => {
                    pending.set(None);
                    error.set(Some(format!("Could not switch data source: {e}")));
                }
            }
            saving.set(false);
        });
    };

    let cancel = move |()| {
        if !*saving.peek() {
            pending.set(None);
        }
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
            if let Some(target) = pending() {
                SwitchConfirm { surface, to_plaid: target, busy: saving(), on_confirm: confirm, on_cancel: cancel }
            }
        }
    }
}

/// The confirm dialog for one switch: which source becomes the truth, and
/// which workarounds appear or disappear.
#[component]
fn SwitchConfirm(
    surface: DataSourceSurface,
    to_plaid: bool,
    busy: bool,
    on_confirm: EventHandler<()>,
    on_cancel: EventHandler<()>,
) -> Element {
    let copy = surface.switch_copy(to_plaid);
    let id = match surface {
        DataSourceSurface::Ledger => "ledger-source-confirm",
        DataSourceSurface::Portfolio => "portfolio-source-confirm",
    };
    rsx! {
        ConfirmDialog {
            id: id.to_owned(),
            title: copy.title.to_owned(),
            confirm_label: if busy { "Switching…".to_owned() } else { copy.confirm_label.to_owned() },
            busy,
            on_confirm,
            on_cancel,
            p { class: "confirm-dialog__lead", "{copy.truth}" }
            p { class: "confirm-dialog__heading", "Appears:" }
            ul { class: "confirm-dialog__list",
                for line in copy.appears.iter() {
                    li { key: "{line}", "{line}" }
                }
            }
            p { class: "confirm-dialog__heading", "Disappears:" }
            ul { class: "confirm-dialog__list",
                for line in copy.disappears.iter() {
                    li { key: "{line}", "{line}" }
                }
            }
            p { class: "modal-dialog__hint",
                "Nothing is deleted. You can switch back at any time."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic)]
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

    /// One tap, on either option, in either mode, never produces a save: the
    /// only outcomes are "ignore" or "ask to confirm".
    #[test]
    fn one_tap_never_changes_the_mode() {
        for current in [false, true] {
            for tapped in [false, true] {
                for blocked in [false, true] {
                    let outcome = on_option_tap(current, tapped, blocked);
                    let expected = if tapped != current && !blocked {
                        TapOutcome::AskToConfirm(tapped)
                    } else {
                        TapOutcome::Ignore
                    };
                    assert_eq!(
                        outcome, expected,
                        "current={current} tapped={tapped} blocked={blocked}"
                    );
                }
            }
        }
    }

    /// With no dialog open (a tap that was cancelled, or none at all), nothing
    /// is saved; Confirm on an open dialog saves exactly the offered mode.
    #[test]
    fn only_confirm_saves_and_it_saves_the_offered_mode() {
        let base = DataSourceModesDto {
            ledger_plaid: false,
            portfolio_plaid: false,
        };
        for surface in [DataSourceSurface::Ledger, DataSourceSurface::Portfolio] {
            assert_eq!(modes_to_save(surface, base, None), None);
            // CSV -> Plaid: a tap asks, Confirm saves Plaid for this surface only.
            let TapOutcome::AskToConfirm(target) = on_option_tap(false, true, false) else {
                panic!("a tap on the other option must ask to confirm");
            };
            let saved = modes_to_save(surface, base, Some(target)).expect("confirm saves");
            assert!(surface.is_plaid(saved));
            assert_eq!(saved, surface.with_plaid(base, true));
            // Plaid -> CSV.
            let plaid = surface.with_plaid(base, true);
            let TapOutcome::AskToConfirm(back) = on_option_tap(true, false, false) else {
                panic!("a tap on the other option must ask to confirm");
            };
            let saved = modes_to_save(surface, plaid, Some(back)).expect("confirm saves");
            assert!(!surface.is_plaid(saved));
        }
    }

    /// Every direction names the new source of truth and lists what appears
    /// and what disappears, and the two directions mirror each other.
    #[test]
    fn switch_copy_covers_both_directions() {
        for surface in [DataSourceSurface::Ledger, DataSourceSurface::Portfolio] {
            let to_plaid = surface.switch_copy(true);
            let to_csv = surface.switch_copy(false);
            assert!(to_plaid.truth.contains("source of truth"));
            assert!(to_csv.truth.contains("source of truth"));
            for copy in [to_plaid, to_csv] {
                assert!(!copy.appears.is_empty() && !copy.disappears.is_empty());
                assert!(copy.title.ends_with('?'));
            }
            assert_ne!(to_plaid.title, to_csv.title);
        }
        let ledger_plaid = DataSourceSurface::Ledger.switch_copy(true);
        let ledger_csv = DataSourceSurface::Ledger.switch_copy(false);
        assert_eq!(ledger_plaid.appears, ledger_csv.disappears);
        assert_eq!(ledger_plaid.disappears, ledger_csv.appears);
    }
}
