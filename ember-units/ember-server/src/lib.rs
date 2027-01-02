//! ember server: the Ember main server (docs/ARCHITECTURE.md §1).
//!
//! Runs agent CLIs headless, stores every session, and pushes updates to clients.

pub mod a2a;
pub mod activity;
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
pub mod guest_door;
pub mod history;
pub mod jobs;
pub mod mcp;
pub mod members;
pub mod owner;
pub mod projects;
pub mod runs;
pub mod runtime_dir;
pub mod sandbox;
pub mod schedules;
pub mod hub;
pub mod integrations;
pub mod knowledge_agents;
pub mod context;
pub mod session;
pub mod session_prs;
pub mod session_shim;
pub mod session_start;
pub mod skills;
pub mod store;
pub mod test_hooks;
pub mod subagents;
pub mod timeline;
pub mod transfers;
pub mod transport;
pub mod ui_text;
pub mod usage;
pub mod vscode_extensions;

/// Shared script helper for unit tests (one source with `tests/common/mod.rs`).
#[cfg(all(test, unix))]
#[path = "../tests/common/mod.rs"]
pub(crate) mod test_exec;
