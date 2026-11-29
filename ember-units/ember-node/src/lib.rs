//! ember node: the execution daemon that runs on each computer (`docs/SPEC.md` §X).
//!
//! It carries out tool actions for sessions whose agents run on ember server: file operations,
//! search, commands (with pipes or a PTY) and background jobs, and describes its environment.
//! It never runs agent CLIs or stores transcripts (FR-X5).
//!
//! - [`api`]: the authenticated HTTP/WebSocket API and [`api::serve`], generic over the listener:
//!   TCP, or the peer-to-peer transport via [`transport`].
//! - [`transport`]: serving the API over the transport (service `ember-node`) to allowed
//!   peers only (SPEC `FR-N1`, `FR-N3`).
//! - [`hub`]: registering this computer to the user's darkpyonix.dev account, and the hub's
//!   address directory and relay (SPEC `FR-N2`).
//! - [`client`]: the node's own typed client, for `ember-term` and the node's API tests. The
//!   server has its own (`ember-server`'s `computers::node_client`, #1182).
//! - [`proto`]: wire types shared by both, from the network driver (`ember_network::node_proto`).
//! - [`term`]: persistent terminal sessions (SPEC §P), owned by the daemon, attachable by many
//!   clients, with a terminal model for redraw on attach; the `ember-term` binary
//!   (`src/bin/ember-term.rs`) attaches a local terminal (e.g. VS Code's) to one.
//!
//! Known limits: jobs live in the daemon's memory and do not survive a daemon restart (terminal
//! sessions do, best effort, through their PTY keepers; see [`term`]); the path
//! policy confines the file API and working directories, not what a command does.
//! - [`transfers`]: receiving files the owner sends through the server (SPEC `FR-F13`).
//! - [`egress`]: the SOCKS5 exit for the remote browser (FR-R1), served as `/egress` (one
//!   WebSocket per proxied TCP connection) and optionally as a plain SOCKS5 listener.

/// OS-level modules in the platform driver (SPEC FR-D3, #1178), re-exported under their old
/// paths for now.
pub use ember_platform::{envinfo, exec, fs_kind, ports};

/// The wire types, the key store and the enrolment seal in the network driver (SPEC FR-D1,
/// #1182), re-exported under their old paths for now.
pub use ember_network::node_proto as proto;
pub use ember_network::node_proto::{enrol_seal, keystore};

pub mod api;
pub mod client;
pub mod config;
pub mod egress;
pub mod enrol;
pub mod enrol_cli;
pub mod exec_server;
pub mod fs;
pub mod fs_watch;
pub mod git;
pub mod git_conflict;
pub mod hub;
pub mod jobs;
pub mod metrics;
pub mod editor_manager;
pub mod editor_settings;
pub mod ose;
pub mod ose_api;
pub mod policy;
pub mod term;
pub mod transfers;
pub mod transport;
