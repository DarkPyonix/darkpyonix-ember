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
//! - [`work`]: the work receiver on service `ember-work` (SPEC `FR-X9a`): commands, terminals and
//!   file operations ([`fs`], SPEC `FR-X9j`) as units of work from the enrolled server.
//! - [`hub`]: registering this computer to the user's darkpyonix.dev account, and the hub's
//!   address directory and relay (SPEC `FR-N2`).
//! - The typed client of this API and its wire types are the network driver's
//!   (`ember_network::node_proto`, SPEC `FR-D1`), shared with ember server.
//! - [`term`]: persistent terminal sessions (SPEC §P), owned by the daemon, attachable by many
//!   clients, with a terminal model for redraw on attach; the `ember-term` binary
//!   (`src/bin/ember-term.rs`) attaches a local terminal (e.g. VS Code's) to one.
//!
//! Known limits: jobs live in the daemon's memory and do not survive a daemon restart (terminal
//! sessions do, best effort, through their PTY keepers; see [`term`]); the path
//! policy confines file operations and working directories, not what a command does.
//! - [`transfers`]: receiving files the owner sends through the server (SPEC `FR-F13`).
//! - [`server_cli`]: shims that run the CLIs registered on the server there, with their I/O
//!   relayed to the node's terminal (SPEC `FR-X8`).
//! - [`egress`]: the SOCKS5 exit for the remote browser (FR-R1), served as work (one
//!   WebSocket per proxied TCP connection) and optionally as a plain SOCKS5 listener.

pub mod api;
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
pub mod policy;
pub mod server_cli;
pub mod term;
pub mod transfers;
pub mod transport;
pub mod work;
