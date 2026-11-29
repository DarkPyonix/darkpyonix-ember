//! ember server: the Ember main server (docs/ARCHITECTURE.md §1).
//!
//! Runs agent CLIs headless, stores every session, and pushes updates to clients.

pub mod a2a;
pub mod accounts;
pub mod agents;
pub mod api;
pub mod auth;
pub mod browser;
pub mod channels;
pub mod chatgpt;
pub mod computers;
pub mod devices;
pub mod door;
pub mod editor_settings;
pub mod egress_proxy;
pub mod enrol_door;
pub mod events;
pub mod fork;
/// Local disk or network share (SPEC FR-L31.24): the code is `ember_platform::fs_kind` (the
/// platform driver, SPEC FR-D3, #1178), which the OSE manager uses on both sides (#896).
pub use ember_platform::fs_kind;
pub mod guest_door;
pub mod history;
pub mod mcp;
pub mod members;
pub mod ose;
pub mod owner;
pub mod projects;
pub mod runtime_dir;
pub mod sandbox;
pub mod schedules;
pub mod hub;
pub mod session;
pub mod session_shim;
pub mod store;
pub mod transfers;
pub mod transport;
pub mod usage;

/// Shared script helper for unit tests (one source with `tests/common/mod.rs`).
#[cfg(all(test, unix))]
#[path = "../tests/common/mod.rs"]
pub(crate) mod test_exec;
