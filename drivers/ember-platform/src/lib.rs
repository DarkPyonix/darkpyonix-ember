//! ember-platform: the OS abstraction each Ember unit takes as a driver (SPEC `FR-D3`).
//!
//! OS differences (`cfg(unix)`, `cfg(windows)`, `cfg(target_os)`) live here, so a unit's logic
//! is the same on every OS (`NFR-L3`). Units name these modules by their `ember_platform` path,
//! and unit code has no `cfg(target_os)` (`.github/scripts/checks/check-no-target-os-in-units.sh`).
//!
//! Always built:
//! - [`os`]: the OS this build runs on, as a value a unit can branch on.
//! - [`open`]: handing a URL to the OS's handler (default browser, Gateway, ...).
//! - [`file`]: opening a file for reading without blocking on a FIFO.
//! - [`vfs`]: a filesystem this process serves to the OS (the project mount, SPEC `FR-X2`, `FR-X8`).
//!
//! Feature `host` (default; ember-server and ember-node):
//! - [`console`]: the terminal a process runs in: size, raw mode, resizes (SPEC `FR-X8`).
//! - [`exec`]: starting commands with pipes or under a PTY, and signalling their process group.
//! - [`envinfo`]: the description of the computer (OS, host, toolchains on `PATH`).
//! - [`fs`]: file hashes and portable errno names.
//! - [`fs_kind`]: local disk or network share (SPEC FR-L31.24).
//! - [`sandbox`]: running a command confined by a sandbox, per OS, and the file scope and
//!   environment policy of sandboxed work (SPEC FR-X9l).
//! - [`sandbox_linux`] (unix, feature `host`): the Linux enforcer, bubblewrap with codex-rs's
//!   bind and mask layout.
//! - [`ports`]: listening TCP ports of owned processes (SPEC FR-P7).
//! - [`socket`] (unix, feature `host`): the per-user unix socket directory and the length check before a bind
//!   (SPEC FR-D3a).
//! - `test_support` (feature `test-support`): a short socket directory inside the repository
//!   for tests (SPEC FR-D3a).
//! - [`machine`]: OS name and version, per-process energy and GPU counters (SPEC FR-X7).
//! - [`types`]: the value types these take and return.
//!
//! Other features: [`fuse`] (`fuse`) and [`projfs`] (`projfs`), the OS front ends of a
//! [`vfs::Filesystem`]; [`keychain`] (`keychain`), [`login_item`] (`login-item`),
//! [`app_entry`], [`app_install`] and [`home_screen`] (`app-entry`),
//! [`self_update`] (`self-update`), [`webview`] (`webview`).

pub mod file;
pub mod open;
pub mod os;
pub mod vfs;

#[cfg(feature = "host")]
pub mod console;
#[cfg(feature = "host")]
pub mod envinfo;
#[cfg(feature = "host")]
pub mod exec;
#[cfg(feature = "host")]
pub mod fs;
#[cfg(feature = "host")]
pub mod fs_kind;
#[cfg(feature = "host")]
pub mod machine;
#[cfg(feature = "host")]
pub mod ports;
#[cfg(all(windows, feature = "host"))]
pub mod pipe;
#[cfg(feature = "host")]
pub mod sandbox;
#[cfg(all(unix, feature = "host"))]
pub mod sandbox_linux;
#[cfg(all(unix, feature = "host"))]
pub mod socket;
#[cfg(feature = "test-support")]
pub mod test_support;
#[cfg(feature = "host")]
pub mod types;

#[cfg(feature = "app-entry")]
pub mod app_entry;
#[cfg(feature = "app-entry")]
pub mod app_install;
#[cfg(feature = "app-entry")]
pub mod home_screen;
#[cfg(feature = "fuse")]
pub mod fuse;
#[cfg(feature = "keychain")]
pub mod keychain;
#[cfg(feature = "projfs")]
pub mod projfs;
#[cfg(feature = "login-item")]
pub mod login_item;
#[cfg(feature = "self-update")]
pub mod self_update;
#[cfg(feature = "webview")]
pub mod webview;
