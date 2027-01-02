//! The web screen window (SPEC `FR-L41.4`, #1243): the `ember-web-window` binary, which shows a
//! page an agent made or a CLI serves in the toolkit's web view, with Ember's own bar above it.
//!
//! - [`cli`]: its arguments, and the lines it and the app exchange. The app starts it with
//!   `crate::app::web_window`.
//! - [`local`]: the page of a phone's web screen, on a loopback port (`FR-L41.6`).
//! - [`page`]: what the page may reach: its requests, its navigation, an offline app's files.
//! - [`capture`]: the page as it stands, for a native app.
//! - `view` (feature `web-window`, off by default): the window. It is the only part that names
//!   the toolkit's web view, so the launcher links none (SPEC NFR-L2).

pub mod capture;
pub mod cli;
pub mod local;
pub mod page;

#[cfg(feature = "web-window")]
mod view;
#[cfg(feature = "web-window")]
pub use view::main;
