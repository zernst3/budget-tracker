//! Key columns: the phone-width switch that collapses wide tables to the
//! columns that matter most (`RUST-DIOXUS-14` primitive, `RUST-DIOXUS-4`
//! context).
//!
//! ## How it works
//!
//! - [`use_key_columns_provider`] (called once in `App`) owns one
//!   [`KeyColumnsContext`]: `enabled`, the user's setting, and `narrow`, whether
//!   the viewport is at or under [`NARROW_MAX_WIDTH_PX`].
//! - Plain HTML tables mark each non-essential `th`/`td` with the
//!   [`OPTIONAL_COL`] class. `App` puts [`ROOT_CLASS`] on its root `div` while the
//!   setting is on, and `mobile.css` hides `.key-cols .col-opt` only inside the
//!   phone-width media query, so desktop layout never changes.
//! - Chorale tables have no per-column class in `chorale-dioxus` 0.2.1, so the
//!   ledger hides its columns through the table state instead, and only while
//!   [`KeyColumnsContext::active`] (setting on AND narrow viewport).
//! - [`KeyColumnsToggle`] is the switch itself. It sits above each wide table;
//!   `mobile.css` shows it only at phone width.
//!
//! ## Storage (`UI-CONSENT-GATED-1`)
//!
//! The setting is kept in `localStorage` under [`STORAGE_KEY`] as `"1"` or `"0"`.
//! This is necessary-category storage under the rule's exception: it is written
//! only when the user taps the switch (the tap is the request), it holds one
//! display preference and nothing that identifies anyone, and the server never
//! reads it. No other client-side storage is written here.

use dioxus::prelude::*;

/// The CSS class on a table's non-essential columns (`th` and `td`).
pub const OPTIONAL_COL: &str = "col-opt";

/// The class `App` puts on its root element while the setting is on.
pub const ROOT_CLASS: &str = "key-cols";

/// The widest viewport, in CSS pixels, that counts as a phone. Mirrors the
/// `@media (max-width: 640px)` blocks in `static/mobile.css`.
pub const NARROW_MAX_WIDTH_PX: u32 = 640;

/// The `localStorage` key for the setting.
pub const STORAGE_KEY: &str = "budget.keyColumns";

/// The setting before the user has chosen: on, so a phone opens on tables that
/// fit the screen.
pub const DEFAULT_ENABLED: bool = true;

/// Cross-tree key-columns state (`RUST-DIOXUS-4`).
#[derive(Clone, Copy, PartialEq)]
pub struct KeyColumnsContext {
    /// The user's setting: collapse wide tables to their key columns.
    pub enabled: Signal<bool>,
    /// Whether the viewport is phone-width (kept current by a media-query
    /// listener on the client; `false` during server rendering).
    pub narrow: Signal<bool>,
}

impl KeyColumnsContext {
    /// Whether tables should show only their key columns right now: the
    /// setting is on and the viewport is phone-width. Reading it subscribes the
    /// caller to both signals.
    #[must_use]
    pub fn active(&self) -> bool {
        key_columns_active((self.enabled)(), (self.narrow)())
    }
}

/// The rule behind [`KeyColumnsContext::active`], kept pure for testing.
#[must_use]
pub const fn key_columns_active(enabled: bool, narrow: bool) -> bool {
    enabled && narrow
}

/// Parse the stored setting. Anything other than `"1"` or `"0"` (nothing
/// stored yet, storage blocked, a stray value) falls back to [`DEFAULT_ENABLED`].
#[must_use]
pub fn parse_stored_setting(raw: Option<&str>) -> bool {
    match raw {
        Some("1") => true,
        Some("0") => false,
        _ => DEFAULT_ENABLED,
    }
}

/// The stored form of a setting.
#[must_use]
pub const fn stored_setting(enabled: bool) -> &'static str {
    if enabled { "1" } else { "0" }
}

/// Create the [`KeyColumnsContext`] and, on the client, load the saved setting
/// and follow the viewport width. Call once, in `App`.
#[must_use]
pub fn use_key_columns_provider() -> KeyColumnsContext {
    let enabled = use_signal(|| DEFAULT_ENABLED);
    let narrow = use_signal(|| false);
    let ctx = use_context_provider(|| KeyColumnsContext { enabled, narrow });

    // One long-lived eval: send the stored setting once, then the media-query
    // state now and on every change. `peek`/`set` only, so this future never
    // subscribes to anything and never restarts.
    #[cfg(target_arch = "wasm32")]
    {
        let mut enabled = enabled;
        let mut narrow = narrow;
        use_future(move || async move {
            let script = format!(
                r"
                let stored = null;
                try {{ stored = window.localStorage.getItem('{STORAGE_KEY}'); }} catch (_) {{}}
                dioxus.send(stored);
                const mq = window.matchMedia('(max-width: {NARROW_MAX_WIDTH_PX}px)');
                dioxus.send(mq.matches);
                mq.addEventListener('change', (e) => dioxus.send(e.matches));
                await new Promise(() => {{}});
                "
            );
            let mut ev = document::eval(&script);
            if let Ok(stored) = ev.recv::<Option<String>>().await {
                let want = parse_stored_setting(stored.as_deref());
                if *enabled.peek() != want {
                    enabled.set(want);
                }
            }
            while let Ok(is_narrow) = ev.recv::<bool>().await {
                if *narrow.peek() != is_narrow {
                    narrow.set(is_narrow);
                }
            }
        });
    }

    ctx
}

/// The key-columns context provided by `App`.
#[must_use]
pub fn use_key_columns() -> KeyColumnsContext {
    use_context::<KeyColumnsContext>()
}

/// The "Show key columns" switch. Shown only at phone width (`mobile.css`);
/// every instance drives the same setting.
#[component]
#[must_use]
pub fn KeyColumnsToggle() -> Element {
    let ctx = use_key_columns();
    let mut enabled = ctx.enabled;
    let on = enabled();
    rsx! {
        div { class: "key-cols-toggle",
            button {
                r#type: "button",
                class: "key-cols-toggle__btn",
                role: "switch",
                "aria-checked": if on { "true" } else { "false" },
                title: "Show only the key columns of wide tables on this phone",
                onclick: move |_| {
                    let next = !enabled();
                    enabled.set(next);
                    // Written only on this tap (UI-CONSENT-GATED-1, see module doc).
                    let script = format!(
                        "try {{ window.localStorage.setItem('{STORAGE_KEY}', '{}'); }} catch (_) {{}}",
                        stored_setting(next)
                    );
                    let _ = document::eval(&script);
                },
                span { class: "key-cols-toggle__track", "aria-hidden": "true",
                    span { class: "key-cols-toggle__thumb" }
                }
                span { "Show key columns" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_columns_apply_only_when_on_and_narrow() {
        assert!(key_columns_active(true, true));
        assert!(!key_columns_active(true, false));
        assert!(!key_columns_active(false, true));
        assert!(!key_columns_active(false, false));
    }

    #[test]
    fn stored_setting_round_trips_and_falls_back_to_the_default() {
        assert!(parse_stored_setting(Some(stored_setting(true))));
        assert!(!parse_stored_setting(Some(stored_setting(false))));
        assert_eq!(parse_stored_setting(None), DEFAULT_ENABLED);
        assert_eq!(parse_stored_setting(Some("yes")), DEFAULT_ENABLED);
    }
}
