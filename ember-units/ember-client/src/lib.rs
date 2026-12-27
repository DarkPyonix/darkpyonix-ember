//! Ember's client unit (INTENT D58, SPEC `FR-D1`): the interface, in one crate.
//!
//! - [`core`]: connection, sync and state model below the UI (SPEC §L, PR-1). UI-independent and
//!   mobile-safe.
//! - [`app`]: the launcher and conversation UI on dioxus-compose, no webview (SPEC §L, E1). The
//!   GUI endpoint, `src/bin/ember-app.rs`, is one call into it.
//! - [`editor`]: the editor core's session layer between [`editor_conn`] and the code editor
//!   widget (SPEC FR-E1..E4).
//! - [`editor_conn`]: the Rust client of a Code-OSS server.
//! - [`gateway`]: the loopback gateway to the server's OSE relay (SPEC FR-W5b).
//! - [`bridge`]: the versioned messages between an IDE window's page and its host (SPEC
//!   FR-B1..B4).
//! - `ide_webview` (feature `ide-webview`, off by default): the standalone IDE window host and
//!   its `ember-ide-webview` binary. The launcher links neither webview (SPEC NFR-L2).
//!
//! - [`web_window`]: the web screen window (SPEC FR-L41.4) and, behind the feature `web-window`
//!   (off by default), its `ember-web-window` binary, which links the toolkit's web view.
//! - [`cli`]: the CLI endpoint (SPEC `FR-D5`); `src/bin/ember.rs` is one call into it.
//!
//! Everything but [`bridge`] and `ide_webview` is behind the default feature `ui`, which holds the
//! UI toolkit: the IDE window host uses nothing else, and is released without it.
//!
//! This file declares modules only. The module named `core` hides the standard `core` crate
//! here, so code at this level would have to write `::core::`.

#[cfg(feature = "ui")]
pub mod app;
pub mod bridge;
#[cfg(feature = "ui")]
pub mod cli;
#[cfg(feature = "ui")]
pub mod core;
#[cfg(feature = "ui")]
pub mod editor;
#[cfg(feature = "ui")]
pub mod editor_conn;
#[cfg(feature = "ui")]
pub mod gateway;
#[cfg(feature = "ui")]
pub mod web_window;

#[cfg(feature = "ide-webview")]
pub mod ide_webview;
