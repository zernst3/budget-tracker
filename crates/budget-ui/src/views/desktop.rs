//! The empty XP desktop (`/desktop`, `RUST-DIOXUS-1`): the wallpaper, Start and
//! the clock, with no window in front. Sign-in lands here at desktop widths;
//! pages open from the Start menu as windows (`components::desktop`).

use dioxus::prelude::*;

use crate::Route;
use crate::components::NavBar;
use crate::services::logout;

/// The bare desktop: only the taskbar, over the wallpaper it paints.
#[component]
#[must_use]
pub fn DesktopView() -> Element {
    let page_nav = use_navigator();
    let on_signout = move |()| {
        spawn(async move {
            let _ = logout().await;
            page_nav.push(Route::Login {});
        });
    };

    rsx! {
        div { class: "app-shell desktop",
            NavBar { on_signout }
            main { class: "desktop__area", aria_label: "Desktop",
                h1 { class: "desktop__title", "Desktop" }
            }
        }
    }
}
