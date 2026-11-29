//! ember-platform: the OS abstraction each Ember unit takes as a driver (SPEC `FR-D3`).
//!
//! OS differences (`cfg(unix)`, `cfg(windows)`, `cfg(target_os)`) live here, so a unit's logic
//! is the same on every OS (`NFR-L3`). Units name these modules by their `ember_platform` path.
//!
//! - [`pty`]: the PTY of a persistent terminal session and its keeper process ([`pty::keeper_main`]).
//! - [`console`]: the terminal a process runs in: size, raw mode, resizes (SPEC `FR-X8`).
//! - [`exec`]: starting commands with pipes or under a PTY, and signalling their process group.
//! - [`envinfo`]: the description of the computer (OS, host, toolchains on `PATH`).
//! - [`fs`]: file hashes and portable errno names.
//! - [`fs_kind`]: local disk or network share (SPEC FR-L31.24).
//! - [`ports`]: listening TCP ports of owned processes (SPEC FR-P7).
//! - [`vfs`]: a filesystem this process serves to the OS (the project mount, SPEC `FR-X8`).
//! - [`projfs`] (feature `projfs`): a [`vfs::Filesystem`] projected into a Windows directory
//!   through the Projected File System.
//! - [`types`]: the value types these take and return.

pub mod console;
pub mod envinfo;
pub mod exec;
pub mod fs;
pub mod fs_kind;
pub mod ports;
#[cfg(feature = "projfs")]
pub mod projfs;
pub mod pty;
pub mod types;
pub mod vfs;
