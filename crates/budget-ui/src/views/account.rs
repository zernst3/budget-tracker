//! The settings view (`/account`, `RUST-DIOXUS-1`): budget settings,
//! retirement goals, backups, and the passkeys used to sign in. There is no authenticator-app section: the second sign-in step is
//! the emailed code (`budget_domain::login_code`).

use dioxus::prelude::*;

use crate::Route;
use crate::components::{NavBar, WindowControls};
use crate::services::logout;
use crate::views::{
    BackupCard, BudgetSettingsPanel, PasskeyCard, RetirementGoalsCard, SpreadsheetBackupCard,
};

/// Budget settings page (`/account`): configure expected monthly income,
/// per-category budgets & assumed-expense flags, and backups.
#[component]
#[must_use]
pub fn AccountView() -> Element {
    let page_nav = use_navigator();
    let on_signout = move |()| {
        spawn(async move {
            let _ = logout().await;
            page_nav.push(Route::Login {});
        });
    };

    rsx! {
        div { class: "app-shell",
            NavBar { on_signout }

            main { class: "page-content",
                WindowControls {}
                h1 { class: "page-title", "Budget & account settings" }

                BudgetSettingsPanel {}

                RetirementGoalsCard {}

                PasskeyCard {}

                SpreadsheetBackupCard {}

                BackupCard {}
            }
        }
    }
}
