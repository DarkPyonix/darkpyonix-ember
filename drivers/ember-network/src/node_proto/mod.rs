//! What ember-server and ember-node share to talk to each other (SPEC `FR-D1`, `FR-X9`), behind
//! the feature `node-proto`.
//!
//! A unit never references another unit, so everything both ends need lives in the network
//! driver, and both units import it from here. The node serves no HTTP: every server to node
//! message is work (`crate::work`, SPEC `FR-X9a`).
//!
//! - This module's root ([`wire`]): the JSON types the server still answers its own clients with
//!   (the node's health as a [`Health`], metrics samples, file errors).
//! - [`keystore`]: secret keys in the OS keystore, with a file fallback (SPEC `FR-S13`).
//! - [`enrol_seal`]: the sealed credential and the server proof of the enrol flow (SPEC
//!   `FR-C2d`, `FR-C2j`).
//!
//! The value types of the platform driver (`CommandSpec`, `ExecEvent` and `PtySize`) live in
//! ember-platform, where the exec and PTY code uses them. [`wire`]'s messages embed them,
//! and callers name them by their `ember_platform::types` path.

pub mod enrol_seal;
pub mod keystore;
pub mod wire;

pub use wire::*;
