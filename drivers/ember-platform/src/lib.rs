//! ember-platform: the OS abstraction each Ember unit takes as a driver (SPEC `FR-D3`).
//!
//! OS differences (`cfg(unix)`, `cfg(windows)`, `cfg(target_os)`) live here, so a unit's logic
//! is the same on every OS (`NFR-L3`). The modules came from ember-node in #1178 (the first cut
//! toward `FR-D1`); ember-node re-exports them under their old paths for now.
//!
//! - [`pty`]: the PTY of a persistent terminal session and its keeper process ([`pty::keeper_main`]).
//! - [`exec`]: starting commands with pipes or under a PTY, and signalling their process group.
//! - [`envinfo`]: the description of the computer (OS, host, toolchains on `PATH`).
//! - [`fs`]: file hashes and portable errno names.
//! - [`fs_kind`]: local disk or network share (SPEC FR-L31.24).
//! - [`ports`]: listening TCP ports of owned processes (SPEC FR-P7).
//! - [`types`]: the value types these take and return.

pub mod envinfo;
pub mod exec;
pub mod fs;
pub mod fs_kind;
pub mod ports;
pub mod pty;
pub mod types;
