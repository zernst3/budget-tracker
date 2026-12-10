//! Reusable primitive components (`RUST-DIOXUS-1` / `RUST-DIOXUS-14`): Button,
//! Modal, Input, and similar. Each primitive has exactly one canonical
//! implementation here; views compose them and never reimplement a primitive
//! inline.
//!
//! ## Primitives
//!
//! - [`nav`] — the application [`NavBar`]: brand + authenticated route links +
//!   sign-out button. Every authenticated page view composes this rather than
//!   reimplementing a nav header inline (`RUST-DIOXUS-14`). Styled via
//!   `/app.css` (FE3).
//!
//! - [`desktop`] — the XP desktop's window manager: which pages are open as
//!   windows, minimised or in front ([`DesktopContext`]), and the title-bar
//!   [`WindowControls`] (minimise, close).
//!
//! - [`key_columns`] — the phone-width "Key columns" switch
//!   ([`KeyColumnsToggle`]) and its cross-tree context: collapses wide tables to
//!   their essential columns.
//!
//! - [`confirm_dialog`] — [`ConfirmDialog`], the XP-styled confirm / cancel
//!   dialog (Escape, Cancel and a tap outside all cancel; only Confirm acts).
//!
//! [`webauthn`] is not a visual primitive but the client-side `WebAuthn` ceremony
//! bridge (`navigator.credentials` via `document::eval`, `RUST-DIOXUS-15`): the
//! reusable, view-agnostic glue the login + budget views call to run the passkey
//! register / authenticate ceremonies in the browser.

pub mod confirm_dialog;
pub mod desktop;
pub mod key_columns;
pub mod nav;
pub mod webauthn;

pub use confirm_dialog::ConfirmDialog;
pub use desktop::{DesktopContext, WindowControls, use_desktop};
pub use key_columns::{KeyColumnsToggle, OPTIONAL_COL, use_key_columns};
pub use nav::NavBar;
