//! ember-platform: the OS abstraction each Ember unit takes as a driver (SPEC `FR-D3`).
//!
//! OS differences (`cfg(unix)`, `cfg(windows)`, `cfg(target_os)`) live here, so a unit's logic
//! is the same on every OS (`NFR-L3`). Units name these modules by their `ember_platform` path.
//!
//! - [`pty`]: the PTY of a persistent terminal session and its keeper process ([`pty::keeper_main`]).
//! - [`exec`]: starting commands with pipes or under a PTY, and signalling their process group.
//! - [`envinfo`]: the description of the computer (OS, host, toolchains on `PATH`).
//! - [`fs`]: file hashes and portable errno names.
//! - [`fs_kind`]: local disk or network share (SPEC FR-L31.24).
//! - [`ports`]: listening TCP ports of owned processes (SPEC FR-P7).
//! - [`socket`] (unix): the per-user unix socket directory and the length check before a bind
//!   (SPEC FR-D3a).
//! - `test_support` (feature `test-support`): a short socket directory inside the repository
//!   for tests (SPEC FR-D3a).
//! - [`types`]: the value types these take and return.

pub mod envinfo;
pub mod exec;
pub mod fs;
pub mod fs_kind;
pub mod ports;
pub mod pty;
#[cfg(unix)]
pub mod socket;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod types;
