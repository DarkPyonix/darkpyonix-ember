//! ember node: the execution daemon that runs on each computer (`docs/SPEC.md` §X).
//!
//! It carries out tool actions for sessions whose agents run on ember server: file operations,
//! search, commands (with pipes or a PTY) and background jobs, and describes its environment.
//! It never runs agent CLIs or stores transcripts (FR-X5).
//!
//! - [`api`]: the node's state, [`api::Node`]. The node serves no HTTP (SPEC `FR-X9h`).
//! - [`transport`]: the node's transport key, listen address and allow-list (SPEC `FR-N1`,
//!   `FR-N3`).
//! - [`work`]: the work receiver on service `ember-work`, the node's one service (SPEC
//!   `FR-X9a`): its description, commands, terminals and file operations ([`fs`], SPEC
//!   `FR-X9j`) as units of work from the enrolled server.
//! - [`hub`]: registering this computer to the user's darkpyonix.dev account, and the hub's
//!   address directory and relay (SPEC `FR-N2`).
//! - The work wire and its client are the network driver's (`ember_network::work`, SPEC
//!   `FR-D1`), shared with ember server.
//! - [`term`]: persistent terminal sessions (SPEC §P), each a client of a core darkpyonix
//!   terminal keeper (FR-P9), attachable by many clients, with a terminal model for redraw on
//!   attach.
//!
//! Known limits: jobs live in the daemon's memory and do not survive a daemon restart (terminal
//! sessions do, through their keepers; see [`term`]); the path
//! policy confines file operations and working directories, not what a command does.
//! - [`transfers`]: receiving files the owner sends through the server (SPEC `FR-F13`).
//! - [`server_cli`]: shims that run the CLIs registered on the server there, with their I/O
//!   relayed to the node's terminal (SPEC `FR-X8`).
//! - [`egress`]: the SOCKS5 exit for the remote browser (FR-R1), served as work (one
//!   `EgressOpen` work stream per proxied TCP connection) and optionally as a plain SOCKS5 listener.

pub mod api;
pub mod config;
pub mod egress;
pub mod enrol;
pub mod enrol_cli;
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
