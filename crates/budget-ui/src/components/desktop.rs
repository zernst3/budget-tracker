//! The XP desktop's window manager: which pages are open as windows, which
//! are minimised, and which one is on top (`RUST-DIOXUS-4` context,
//! `RUST-DIOXUS-14` primitive).
//!
//! ## Model
//!
//! Every signed-in page (Ledger, Cash flow, Pending, Portfolio, Settings) is a window,
//! named by a [`WindowId`]. The URL says which window has focus: `/budget`
//! focuses the Ledger window, and `/desktop` is the bare desktop with no window
//! in front. [`DesktopState`] holds the rest:
//!
//! - `open`: the open windows in the order they were opened, which is the order
//!   of their taskbar buttons. A page gets a button only once it is opened.
//! - `stack`: the same windows from back to front (the last one is on top).
//! - `minimized`: open windows that are hidden but keep their button.
//! - `maximized`: open windows that fill the desktop above the taskbar (kept
//!   through minimise and restore, as in Windows XP).
//!
//! Opening a page (from the Start menu, a taskbar button, or a direct URL)
//! calls [`DesktopState::show`]. The title-bar close button calls
//! [`DesktopState::close`] (the window and its button go), and minimise calls
//! [`DesktopState::minimize`] (the window hides, the button stays). The middle
//! button, or a double-click on the title bar, calls
//! [`DesktopState::toggle_maximized`]. Close and minimise return
//! the window that comes to the front next, or `None` for the bare desktop, and
//! the caller navigates there. Every rule is a pure method, unit-tested below.
//!
//! Phones keep their one-page taskbar: `mobile.css` shows only the focused
//! window's button and hides the title-bar buttons, and sign-in still lands on
//! the Ledger there ([`landing_route`]).
//!
//! ## Storage (`UI-CONSENT-GATED-1`)
//!
//! The open set is kept in `sessionStorage` under [`STORAGE_KEY`] so a page
//! reload restores the windows as they were. This is necessary-category
//! storage under the rule's exception, the same footing as the key-columns
//! setting (`key_columns.rs`): it changes only when the user opens, closes or
//! minimises a window (the click is the request), it holds window names and
//! nothing that identifies anyone, the server never reads it, and it dies with
//! the tab. Sign-out and the sign-in page remove it ([`DesktopContext::clear`]),
//! so the next sign-in starts on an empty desktop.

use dioxus::prelude::*;

use crate::Route;

/// The `sessionStorage` key holding the open set.
pub const STORAGE_KEY: &str = "budget.desktop.windows";

/// One signed-in page, shown as a window on the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowId {
    /// `/budget`.
    Ledger,
    /// `/cash-flow`.
    CashFlow,
    /// `/pending`.
    Pending,
    /// `/portfolio`.
    Portfolio,
    /// `/account`.
    Settings,
}

impl WindowId {
    /// Every window, in Start-menu order.
    pub const ALL: [Self; 5] = [
        Self::Ledger,
        Self::CashFlow,
        Self::Pending,
        Self::Portfolio,
        Self::Settings,
    ];

    /// The stable name used in storage.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Ledger => "ledger",
            Self::CashFlow => "cash-flow",
            Self::Pending => "pending",
            Self::Portfolio => "portfolio",
            Self::Settings => "settings",
        }
    }

    /// The window a stored name refers to (`None` for anything unknown).
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|w| w.key() == key)
    }

    /// The route that shows this window.
    #[must_use]
    pub const fn route(self) -> Route {
        match self {
            Self::Ledger => Route::LedgerView {},
            Self::CashFlow => Route::CashFlowView {},
            Self::Pending => Route::PendingView {},
            Self::Portfolio => Route::PortfolioReviewView {},
            Self::Settings => Route::AccountView {},
        }
    }

    /// The window a route shows (`None` for sign-in and the bare desktop).
    #[must_use]
    pub const fn from_route(route: &Route) -> Option<Self> {
        match route {
            Route::LedgerView {} => Some(Self::Ledger),
            Route::CashFlowView {} => Some(Self::CashFlow),
            Route::PendingView {} => Some(Self::Pending),
            Route::PortfolioReviewView {} => Some(Self::Portfolio),
            Route::AccountView {} => Some(Self::Settings),
            Route::Login {} | Route::DesktopView {} => None,
        }
    }

    /// Short label (taskbar button and Start-menu entry).
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ledger => "Ledger",
            Self::CashFlow => "Cash flow",
            Self::Pending => "Pending",
            Self::Portfolio => "Portfolio",
            Self::Settings => "Settings",
        }
    }

    /// One-line hint under the label in the Start menu.
    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::Ledger => "This month's budget and transactions",
            Self::CashFlow => "Bank balances, money in and out, after pending",
            Self::Pending => "Triage new and pending charges",
            Self::Portfolio => "Accounts, holdings and net worth",
            Self::Settings => "Budget, passkeys and backups",
        }
    }

    /// Decorative glyph beside the label (hidden from screen readers).
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Ledger => "📒",
            Self::CashFlow => "💵",
            Self::Pending => "📥",
            Self::Portfolio => "📈",
            Self::Settings => "⚙️",
        }
    }
}

/// Where sign-in lands: the empty desktop at desktop widths, the Ledger on a
/// phone (which keeps its one-page taskbar).
#[must_use]
pub const fn landing_route(narrow: bool) -> Route {
    if narrow {
        Route::LedgerView {}
    } else {
        Route::DesktopView {}
    }
}

/// What a click on a taskbar button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarClick {
    /// Bring the window to the front (restoring it if minimised).
    Show,
    /// The window is already in front: minimise it, as Windows XP does.
    Minimize,
}

/// The open windows: see the module docs for the model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopState {
    open: Vec<WindowId>,
    stack: Vec<WindowId>,
    minimized: Vec<WindowId>,
    maximized: Vec<WindowId>,
}

impl DesktopState {
    /// The open windows in taskbar order.
    #[must_use]
    pub fn open_windows(&self) -> &[WindowId] {
        &self.open
    }

    /// Whether `id` is open but minimised.
    #[must_use]
    pub fn is_minimized(&self, id: WindowId) -> bool {
        self.minimized.contains(&id)
    }

    /// Whether `id` is open and maximised.
    #[must_use]
    pub fn is_maximized(&self, id: WindowId) -> bool {
        self.maximized.contains(&id)
    }

    /// Maximise `id`, or restore it to its default size if it is maximised.
    /// Only an open window can be maximised.
    pub fn toggle_maximized(&mut self, id: WindowId) {
        if self.maximized.contains(&id) {
            self.maximized.retain(|w| *w != id);
        } else if self.open.contains(&id) {
            self.maximized.push(id);
        }
    }

    /// Whether nothing is open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// Open `id` if needed, restore it if minimised, and bring it to the front.
    pub fn show(&mut self, id: WindowId) {
        if !self.open.contains(&id) {
            self.open.push(id);
        }
        self.minimized.retain(|w| *w != id);
        self.stack.retain(|w| *w != id);
        self.stack.push(id);
    }

    /// Close `id`: the window and its taskbar button go. Returns the window
    /// that comes to the front next (`None` = the bare desktop).
    pub fn close(&mut self, id: WindowId) -> Option<WindowId> {
        self.open.retain(|w| *w != id);
        self.stack.retain(|w| *w != id);
        self.minimized.retain(|w| *w != id);
        self.maximized.retain(|w| *w != id);
        self.top_visible()
    }

    /// Minimise `id`: the window hides and keeps its taskbar button. Returns
    /// the window that comes to the front next (`None` = the bare desktop).
    pub fn minimize(&mut self, id: WindowId) -> Option<WindowId> {
        if self.open.contains(&id) && !self.minimized.contains(&id) {
            self.minimized.push(id);
            // A minimised window drops to the back of the stack.
            self.stack.retain(|w| *w != id);
            self.stack.insert(0, id);
        }
        self.top_visible()
    }

    /// The frontmost window that is not minimised.
    #[must_use]
    pub fn top_visible(&self) -> Option<WindowId> {
        self.stack
            .iter()
            .rev()
            .copied()
            .find(|w| !self.minimized.contains(w))
    }

    /// The taskbar buttons to draw while `focused` is the window in front:
    /// the open windows, plus `focused` itself if the set has not caught up
    /// yet (server rendering, or the first client render before the stored
    /// set loads), so the server and client agree.
    #[must_use]
    pub fn taskbar_buttons(&self, focused: Option<WindowId>) -> Vec<WindowId> {
        let mut buttons = self.open.clone();
        if let Some(id) = focused
            && !buttons.contains(&id)
        {
            buttons.push(id);
        }
        buttons
    }

    /// What a click on `id`'s taskbar button does while `focused` is in front.
    #[must_use]
    pub fn taskbar_click(&self, id: WindowId, focused: Option<WindowId>) -> TaskbarClick {
        if focused == Some(id) && !self.is_minimized(id) {
            TaskbarClick::Minimize
        } else {
            TaskbarClick::Show
        }
    }

    /// The stored form: `open=a,b;stack=a,b;min=b;max=a`. Only `[a-z=,;]`, so it is
    /// safe to embed in a quoted JavaScript string.
    #[must_use]
    pub fn to_storage(&self) -> String {
        let join = |ids: &[WindowId]| ids.iter().map(|w| w.key()).collect::<Vec<_>>().join(",");
        format!(
            "open={};stack={};min={};max={}",
            join(&self.open),
            join(&self.stack),
            join(&self.minimized),
            join(&self.maximized)
        )
    }

    /// Parse the stored form. Anything malformed or unknown is dropped, and the
    /// result always keeps the model's invariants (no duplicates; the stack
    /// and the minimised and maximised sets hold only open windows; every open window is in
    /// the stack).
    #[must_use]
    pub fn from_storage(raw: &str) -> Self {
        let mut open = Vec::new();
        let mut stack = Vec::new();
        let mut minimized = Vec::new();
        let mut maximized = Vec::new();
        for part in raw.split(';') {
            let Some((name, list)) = part.split_once('=') else {
                continue;
            };
            let target = match name {
                "open" => &mut open,
                "stack" => &mut stack,
                "min" => &mut minimized,
                "max" => &mut maximized,
                _ => continue,
            };
            for id in list.split(',').filter_map(WindowId::from_key) {
                if !target.contains(&id) {
                    target.push(id);
                }
            }
        }
        stack.retain(|w| open.contains(w));
        minimized.retain(|w| open.contains(w));
        maximized.retain(|w| open.contains(w));
        for (i, w) in open.iter().enumerate() {
            if !stack.contains(w) {
                stack.insert(i.min(stack.len()), *w);
            }
        }
        Self {
            open,
            stack,
            minimized,
            maximized,
        }
    }
}

/// Cross-tree desktop state (`RUST-DIOXUS-4`), provided by `App`.
#[derive(Clone, Copy, PartialEq)]
pub struct DesktopContext {
    /// The open windows.
    pub state: Signal<DesktopState>,
    /// Whether the stored set has been read (client only).
    loaded: Signal<bool>,
    /// Whether [`Self::clear`] ran before the stored set was read, in which
    /// case the stale stored set must not be restored.
    cleared: Signal<bool>,
}

impl DesktopContext {
    /// Whether the stored set has been read. Reading it subscribes the caller.
    #[must_use]
    pub fn loaded(&self) -> bool {
        (self.loaded)()
    }

    /// Forget every open window and remove the stored set (sign-out, and the
    /// sign-in page).
    pub fn clear(&mut self) {
        self.cleared.set(true);
        if !self.state.peek().is_empty() {
            self.state.set(DesktopState::default());
        }
        let _ = document::eval(&format!(
            "try {{ window.sessionStorage.removeItem('{STORAGE_KEY}'); }} catch (_) {{}}"
        ));
    }
}

/// Create the [`DesktopContext`] and, on the client, restore the stored set and
/// keep storage in step with it. Call once, in `App`.
#[must_use]
pub fn use_desktop_provider() -> DesktopContext {
    let state = use_signal(DesktopState::default);
    let loaded = use_signal(|| false);
    let cleared = use_signal(|| false);
    let ctx = use_context_provider(|| DesktopContext {
        state,
        loaded,
        cleared,
    });

    #[cfg(target_arch = "wasm32")]
    {
        let mut state = state;
        let mut loaded = loaded;
        use_future(move || async move {
            let script = format!(
                r"
                let stored = null;
                try {{ stored = window.sessionStorage.getItem('{STORAGE_KEY}'); }} catch (_) {{}}
                dioxus.send(stored);
                "
            );
            let mut ev = document::eval(&script);
            if let Ok(Some(stored)) = ev.recv::<Option<String>>().await
                && !*cleared.peek()
            {
                state.set(DesktopState::from_storage(&stored));
            }
            loaded.set(true);
        });

        // Write the set back whenever it changes (it changes only on a user's
        // open / close / minimise, see the module docs).
        use_effect(move || {
            let current = state.read().clone();
            if !loaded() {
                return;
            }
            let script = if current.is_empty() {
                format!(
                    "try {{ window.sessionStorage.removeItem('{STORAGE_KEY}'); }} catch (_) {{}}"
                )
            } else {
                format!(
                    "try {{ window.sessionStorage.setItem('{STORAGE_KEY}', '{}'); }} catch (_) {{}}",
                    current.to_storage()
                )
            };
            let _ = document::eval(&script);
        });
    }

    ctx
}

/// The desktop context provided by `App`.
#[must_use]
pub fn use_desktop() -> DesktopContext {
    use_context::<DesktopContext>()
}

/// Bring the window for the current route to the front once the stored set has
/// loaded. Called by `NavBar`, which every signed-in page renders, so a direct
/// URL, a Start-menu link and a taskbar button all open their window the same
/// way.
pub fn use_show_current_window(current: Option<WindowId>) {
    let ctx = use_desktop();
    let mut state = ctx.state;
    use_effect(use_reactive((&current,), move |(current,)| {
        if !ctx.loaded() {
            return;
        }
        if let Some(id) = current {
            let mut next = state.peek().clone();
            next.show(id);
            if next != *state.peek() {
                state.set(next);
            }
        }
    }));
}

/// The minimise, maximise / restore and close buttons at the right of a
/// window's title bar, plus a transparent strip over the bar that toggles
/// maximise on a double-click.
///
/// Rendered as the first child of a page's `main.page-content`;
/// `xp-taskbar.css` puts it over the title bar. Close removes the window and
/// its taskbar button; minimise hides the window and keeps the button. Either
/// way the next window in the stack comes to the front, or the bare desktop if
/// none is left. Maximise fills the desktop above the taskbar (`NavBar` marks
/// it with `.taskbar-root--maximized`, the CSS hook); restore returns to the
/// default size.
#[component]
#[must_use]
pub fn WindowControls() -> Element {
    let route = use_route::<Route>();
    let Some(id) = WindowId::from_route(&route) else {
        return rsx! {};
    };
    let mut state = use_desktop().state;
    let nav = use_navigator();
    let go = move |next: Option<WindowId>| {
        nav.push(next.map_or(Route::DesktopView {}, WindowId::route));
    };
    let maximized = state.read().is_maximized(id);

    rsx! {
        div {
            class: "window-titlebar-hit",
            "aria-hidden": "true",
            ondoubleclick: move |_| state.with_mut(|s| s.toggle_maximized(id)),
        }
        div { class: "window-controls",
            button {
                r#type: "button",
                class: "window-controls__btn window-controls__btn--min",
                title: "Minimize",
                aria_label: "Minimize {id.label()}",
                onclick: move |_| {
                    let next = state.with_mut(|s| s.minimize(id));
                    go(next);
                },
                span { class: "window-controls__glyph", "aria-hidden": "true" }
            }
            button {
                r#type: "button",
                class: if maximized { "window-controls__btn window-controls__btn--restore" } else { "window-controls__btn window-controls__btn--max" },
                title: if maximized { "Restore" } else { "Maximize" },
                aria_label: if maximized { "Restore {id.label()}" } else { "Maximize {id.label()}" },
                onclick: move |_| state.with_mut(|s| s.toggle_maximized(id)),
                span { class: "window-controls__glyph", "aria-hidden": "true" }
            }
            button {
                r#type: "button",
                class: "window-controls__btn window-controls__btn--close",
                title: "Close",
                aria_label: "Close {id.label()}",
                onclick: move |_| {
                    let next = state.with_mut(|s| s.close(id));
                    go(next);
                },
                span { class: "window-controls__glyph", "aria-hidden": "true" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use WindowId::{Ledger, Pending, Portfolio, Settings};

    #[test]
    fn starts_empty_with_no_buttons() {
        let s = DesktopState::default();
        assert!(s.is_empty());
        assert!(s.taskbar_buttons(None).is_empty());
        assert_eq!(s.top_visible(), None);
    }

    #[test]
    fn opening_adds_a_button_in_open_order_once() {
        let mut s = DesktopState::default();
        s.show(Pending);
        s.show(Ledger);
        s.show(Pending);
        assert_eq!(s.open_windows(), &[Pending, Ledger]);
        assert_eq!(s.top_visible(), Some(Pending));
    }

    #[test]
    fn close_removes_the_button_and_focuses_the_next_window() {
        let mut s = DesktopState::default();
        s.show(Ledger);
        s.show(Pending);
        s.show(Portfolio);
        assert_eq!(s.close(Portfolio), Some(Pending));
        assert_eq!(s.open_windows(), &[Ledger, Pending]);
        assert_eq!(s.close(Pending), Some(Ledger));
        assert_eq!(s.close(Ledger), None);
        assert!(s.is_empty());
    }

    #[test]
    fn minimize_keeps_the_button_and_show_restores() {
        let mut s = DesktopState::default();
        s.show(Ledger);
        s.show(Settings);
        assert_eq!(s.minimize(Settings), Some(Ledger));
        assert_eq!(s.open_windows(), &[Ledger, Settings]);
        assert!(s.is_minimized(Settings));
        // Minimising the last visible window leaves the bare desktop.
        assert_eq!(s.minimize(Ledger), None);
        s.show(Settings);
        assert!(!s.is_minimized(Settings));
        assert_eq!(s.top_visible(), Some(Settings));
        // Closing skips minimised windows when choosing who comes forward.
        assert_eq!(s.close(Settings), None);
    }

    #[test]
    fn maximize_toggles_survives_minimize_and_clears_on_close() {
        let mut s = DesktopState::default();
        s.toggle_maximized(Ledger);
        assert!(
            !s.is_maximized(Ledger),
            "a closed window cannot be maximised"
        );
        s.show(Ledger);
        s.show(Pending);
        s.toggle_maximized(Ledger);
        assert!(s.is_maximized(Ledger) && !s.is_maximized(Pending));
        let _ = s.minimize(Ledger);
        s.show(Ledger);
        assert!(
            s.is_maximized(Ledger),
            "restoring from the taskbar keeps it maximised"
        );
        s.toggle_maximized(Ledger);
        assert!(!s.is_maximized(Ledger));
        s.toggle_maximized(Pending);
        let _ = s.close(Pending);
        s.show(Pending);
        assert!(
            !s.is_maximized(Pending),
            "a reopened window starts at its default size"
        );
    }

    #[test]
    fn taskbar_click_minimizes_the_front_window_and_shows_the_others() {
        let mut s = DesktopState::default();
        s.show(Ledger);
        s.show(Pending);
        assert_eq!(
            s.taskbar_click(Pending, Some(Pending)),
            TaskbarClick::Minimize
        );
        assert_eq!(s.taskbar_click(Ledger, Some(Pending)), TaskbarClick::Show);
        let _ = s.minimize(Pending);
        assert_eq!(s.taskbar_click(Pending, None), TaskbarClick::Show);
    }

    #[test]
    fn taskbar_shows_the_focused_window_before_the_set_catches_up() {
        let s = DesktopState::default();
        assert_eq!(s.taskbar_buttons(Some(Ledger)), vec![Ledger]);
    }

    #[test]
    fn storage_round_trips() {
        let mut s = DesktopState::default();
        s.show(Ledger);
        s.show(Portfolio);
        s.show(Settings);
        let _ = s.minimize(Portfolio);
        s.toggle_maximized(Settings);
        let raw = s.to_storage();
        assert!(
            raw.chars()
                .all(|c| c.is_ascii_lowercase() || "=,;".contains(c))
        );
        assert_eq!(DesktopState::from_storage(&raw), s);
        assert!(DesktopState::from_storage(&raw).is_maximized(Settings));
        // A set stored before maximise existed still loads.
        let old = DesktopState::from_storage("open=ledger;stack=ledger;min=");
        assert_eq!(old.open_windows(), &[Ledger]);
        assert!(!old.is_maximized(Ledger));
    }

    #[test]
    fn storage_parse_drops_junk_and_repairs_invariants() {
        let s = DesktopState::from_storage(
            "open=ledger,bogus,ledger,pending;stack=settings,pending;min=settings,pending;max=settings,ledger;x=1;junk",
        );
        assert_eq!(s.open_windows(), &[Ledger, Pending]);
        assert!(s.is_minimized(Pending));
        assert!(!s.is_minimized(Settings));
        assert!(s.is_maximized(Ledger) && !s.is_maximized(Settings));
        assert_eq!(s.top_visible(), Some(Ledger));
        assert_eq!(DesktopState::from_storage(""), DesktopState::default());
    }

    #[test]
    fn routes_and_keys_map_both_ways() {
        for w in WindowId::ALL {
            assert_eq!(WindowId::from_route(&w.route()), Some(w));
            assert_eq!(WindowId::from_key(w.key()), Some(w));
        }
        assert_eq!(WindowId::from_route(&Route::DesktopView {}), None);
        assert_eq!(WindowId::from_route(&Route::Login {}), None);
    }

    #[test]
    fn sign_in_lands_on_the_desktop_except_on_phones() {
        assert!(landing_route(false) == Route::DesktopView {});
        assert!(landing_route(true) == Route::LedgerView {});
    }
}
