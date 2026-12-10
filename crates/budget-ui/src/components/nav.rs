//! `NavBar` — the application navigation primitive (`RUST-DIOXUS-14`).
//!
//! Exactly one canonical implementation of the navigation lives here; every
//! page view composes it rather than reimplementing a nav header inline.
//!
//! It renders as a Windows XP-style **taskbar** fixed to the bottom of the
//! screen (on desktop and phone alike):
//!
//!   - A green **Start** button that opens and closes the Start menu.
//!   - One taskbar button per authenticated route (Ledger, Pending, Portfolio,
//!     Settings). The active route gets the `.active` class from the Dioxus
//!     router. On phones only the active one shows, like a single open window.
//!   - A tray on the right with a clock.
//!
//! The **Start menu** is a two-column panel above the Start button: the route
//! links (with a one-line hint each) on the left, the wallpaper credit on the
//! right, and "Sign out" in its footer. It closes on a link tap, on a tap
//! outside it, on Escape, or on a second Start tap.
//!
//! "Sign out" delegates to the parent view via the `on_signout:
//! EventHandler<()>` prop, so the view owns the navigation-after-logout and the
//! nav has no server-function call of its own.
//!
//! ## Styling
//!
//! The layout comes from `app.css`; the XP look from `xp.css` (both served at
//! `/app.css`). CSS classes: `.taskbar`, `.taskbar__start`, `.taskbar__task`
//! (active = `.active`), `.taskbar__tray`, `.start-menu`, `.start-menu__item`,
//! `.start-menu__signout`, `.start-menu-backdrop`.

use dioxus::prelude::*;

use crate::Route;

/// The DOM id of the Start menu panel (the Start button's `aria-controls`).
const START_MENU_ID: &str = "start-menu";

/// One authenticated destination in the taskbar and the Start menu.
struct NavItem {
    /// The route the link opens.
    to: Route,
    /// Short label (taskbar button and Start menu entry).
    label: &'static str,
    /// One-line hint under the label in the Start menu.
    hint: &'static str,
    /// Decorative glyph beside the label (hidden from screen readers).
    glyph: &'static str,
}

/// Every authenticated route, in menu order.
fn nav_items() -> [NavItem; 5] {
    [
        NavItem {
            to: Route::LedgerView {},
            label: "Ledger",
            hint: "This month's budget and transactions",
            glyph: "📒",
        },
        NavItem {
            to: Route::CashFlowView {},
            label: "Cash flow",
            hint: "Bank balances, money in and out, after pending",
            glyph: "💵",
        },
        NavItem {
            to: Route::PendingView {},
            label: "Pending",
            hint: "Triage new and pending charges",
            glyph: "📥",
        },
        NavItem {
            to: Route::PortfolioReviewView {},
            label: "Portfolio",
            hint: "Accounts, holdings and net worth",
            glyph: "📈",
        },
        NavItem {
            to: Route::AccountView {},
            label: "Settings",
            hint: "Budget, passkeys and backups",
            glyph: "⚙️",
        },
    ]
}

/// Application navigation: the XP-style taskbar plus its Start menu.
///
/// Composed by every authenticated page view. The parent view provides the
/// `on_signout` callback so the view controls its own logout flow (the nav has
/// no dependency on any server function, keeping it a pure primitive).
///
/// ### Props
///
/// - `on_signout` — called when the user clicks "Sign out" in the Start menu.
///   The parent view should call `logout()` + navigate to `Route::Login {}`.
#[component]
#[must_use]
pub fn NavBar(on_signout: EventHandler<()>) -> Element {
    let mut menu_open = use_signal(|| false);
    let open = menu_open();
    let clock = use_taskbar_clock();

    rsx! {
        div {
            class: "taskbar-root",
            onkeydown: move |evt: KeyboardEvent| {
                if evt.key() == Key::Escape && *menu_open.peek() {
                    menu_open.set(false);
                }
            },

            if open {
                // Tapping anywhere outside the menu closes it.
                div {
                    class: "start-menu-backdrop",
                    "aria-hidden": "true",
                    onclick: move |_| menu_open.set(false),
                }
                StartMenu {
                    on_close: move |()| menu_open.set(false),
                    on_signout: move |()| {
                        menu_open.set(false);
                        on_signout.call(());
                    },
                }
            }

            nav {
                class: "taskbar",
                role: "navigation",
                "aria-label": "Main navigation",

                button {
                    class: if open { "taskbar__start taskbar__start--open" } else { "taskbar__start" },
                    r#type: "button",
                    "aria-expanded": if open { "true" } else { "false" },
                    "aria-controls": START_MENU_ID,
                    onclick: move |_| {
                        let next = !*menu_open.peek();
                        menu_open.set(next);
                    },
                    StartMark {}
                    span { class: "taskbar__start-label", "start" }
                }

                div { class: "taskbar__tasks",
                    for item in nav_items() {
                        Link {
                            key: "{item.label}",
                            to: item.to,
                            class: "taskbar__task",
                            active_class: "active",
                            span { class: "taskbar__task-glyph", "aria-hidden": "true", "{item.glyph}" }
                            span { class: "taskbar__task-label", "{item.label}" }
                        }
                    }
                }

                div { class: "taskbar__tray",
                    span { class: "taskbar__clock", "aria-label": "Current time", "{clock}" }
                }
            }
        }
    }
}

/// The Start menu panel: route links, the wallpaper credit, and Sign out.
#[component]
fn StartMenu(on_close: EventHandler<()>, on_signout: EventHandler<()>) -> Element {
    rsx! {
        div {
            id: START_MENU_ID,
            class: "start-menu",
            role: "dialog",
            "aria-label": "Start menu",

            div { class: "start-menu__header",
                span { class: "start-menu__avatar", "aria-hidden": "true", "$" }
                span { class: "start-menu__user", "Budget Tracker" }
            }

            div { class: "start-menu__body",
                ul { class: "start-menu__programs",
                    for item in nav_items() {
                        li { key: "{item.label}",
                            Link {
                                to: item.to,
                                class: "start-menu__item",
                                active_class: "active",
                                onclick: move |_| on_close.call(()),
                                span { class: "start-menu__glyph", "aria-hidden": "true", "{item.glyph}" }
                                span { class: "start-menu__text",
                                    span { class: "start-menu__label", "{item.label}" }
                                    span { class: "start-menu__hint", "{item.hint}" }
                                }
                            }
                        }
                    }
                }

                div { class: "start-menu__places",
                    p { class: "start-menu__heading", "About" }
                    p { class: "start-menu__credit",
                        "Wallpaper: "
                        a {
                            href: "https://thiojoe.art/bliss-neue",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            "“Bliss Neue”"
                        }
                        " by ThioJoe, licensed "
                        a {
                            href: "https://creativecommons.org/licenses/by-nc/4.0/",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            "CC BY-NC 4.0"
                        }
                        ". Resized and recompressed for this app."
                    }
                    p { class: "start-menu__credit",
                        "Theme inspired by Windows XP. Not affiliated with or endorsed by Microsoft."
                    }
                }
            }

            div { class: "start-menu__footer",
                button {
                    class: "start-menu__signout",
                    r#type: "button",
                    onclick: move |_| on_signout.call(()),
                    span { class: "start-menu__signout-icon", "aria-hidden": "true", "⏻" }
                    "Sign out"
                }
            }
        }
    }
}

/// The Start button's mark: an original four-colour bar chart (a nod to a
/// budget app), drawn inline. Deliberately not any operating-system logo.
#[component]
fn StartMark() -> Element {
    rsx! {
        svg {
            class: "taskbar__start-mark",
            "aria-hidden": "true",
            view_box: "0 0 20 20",
            width: "20",
            height: "20",
            rect { x: "1", y: "11", width: "4", height: "8", rx: "1", fill: "#e8463a" }
            rect { x: "6", y: "7", width: "4", height: "12", rx: "1", fill: "#f5b62b" }
            rect { x: "11", y: "4", width: "4", height: "15", rx: "1", fill: "#4fb34a" }
            rect { x: "16", y: "1", width: "3", height: "18", rx: "1", fill: "#3d8be0" }
        }
    }
}

/// The time zone the tray clock shows: the app's fixed home time zone (`D2`),
/// the same one month boundaries are computed in. Pinned rather than left to
/// the browser (`UI-UTC-DATES-1`). Only the browser build runs the clock.
#[cfg(target_arch = "wasm32")]
const CLOCK_TIME_ZONE: &str = "America/New_York";

/// The tray clock text ("9:41 PM"), refreshed every 15 seconds in the browser.
///
/// Empty on the server and until the first tick, so the server-rendered HTML
/// and the hydrated client agree (no hydration mismatch).
fn use_taskbar_clock() -> Signal<String> {
    let clock = use_signal(String::new);

    #[cfg(target_arch = "wasm32")]
    {
        let mut clock = clock;
        use_future(move || async move {
            let script = format!(
                r"
                const opts = {{ hour: 'numeric', minute: '2-digit', timeZone: '{CLOCK_TIME_ZONE}' }};
                const fmt = () => new Intl.DateTimeFormat('en-US', opts).format(new Date());
                dioxus.send(fmt());
                const timer = setInterval(() => dioxus.send(fmt()), 15000);
                await new Promise(() => {{}});
                clearInterval(timer);
                "
            );
            let mut ev = document::eval(&script);
            while let Ok(now) = ev.recv::<String>().await {
                if *clock.peek() != now {
                    clock.set(now);
                }
            }
        });
    }

    clock
}
