//! The IDE window bridge (SPEC §B, ARCHITECTURE.md §3, INTENT.md D11).
//!
//! The webview side is `ember-units/ember-client/assets/ide-webview/detach.js`, which the
//! `ember-ide-webview` window injects into the VS Code workbench. It posts
//! JSON messages through the platform's own webview message API
//! (`WKScriptMessageHandler` named [`HANDLER_NAME`] on macOS/iOS, WebView2 `postMessage` on
//! Windows); the native shell hands the received string to this crate.
//!
//! - [`messages`]: the wire types and `encode`/`decode`; unknown kinds are logged and
//!   kept, not dropped (FR-B2).
//! - [`webview_bridge`]: the [`WebviewBridge`] trait every platform implements, plus a
//!   [`LoopbackBridge`] for tests. The platform implementation is the `ember-ide-webview`
//!   window (`crate::ide_webview`, feature `ide-webview`); this module links no webview.
//! - [`host`]: what the native host does with a message: it turns a `tab_detach` into an
//!   `open_window` request for a [`WindowOpener`] (FR-B3) and pushes
//!   `sibling_window_closed` back into webviews (FR-B4).
//!
//! The same message schema is meant to be reused by the Ember editor core later; only the
//! `editor` field (`"vscode-web"` today) changes.

pub mod webview_bridge;
pub mod host;
pub mod messages;
mod url;

pub use webview_bridge::{BridgeError, LoopbackBridge, WebviewBridge};
pub use host::{epoch_ms_now, notify_sibling_closed, BridgeHost, HostOutcome, WindowOpener};
pub use messages::{
    decode, encode, BridgeMessage, DecodeError, Inbound, OpenWindow, Position,
    Range, ScreenPoint, Scroll, SiblingWindowClosed, TabDetach, WorkbenchReady, Workspace, HANDLER_NAME,
};
