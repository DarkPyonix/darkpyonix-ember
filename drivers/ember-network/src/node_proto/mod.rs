//! What ember-server and ember-node share to talk to each other (SPEC `FR-D1`, `FR-X9`), behind
//! the feature `node-proto`.
//!
//! A unit never references another unit, so everything both ends need lives in the network
//! driver, and both units import it from here. The wire is JSON over HTTP and WebSocket; lane C
//! of the D58 plan moves each route group to the schema protocol of `FR-X9`, and the JSON types of
//! a route group leave [`wire`] in the same change.
//!
//! - This module's root ([`wire`]): every request and response type of the node API.
//! - [`client`] (feature `node-client`): the one typed client of the node API.
//! - [`editor`]: the bodies of the node's editor routes and their checks.
//! - [`socks5`]: the SOCKS5 values of the `/egress` stream and a small SOCKS5 client.
//! - [`keystore`]: secret keys in the OS keystore, with a file fallback (SPEC `FR-S13`).
//! - [`enrol_seal`]: the sealed credential and the server proof of the enrol flow (SPEC
//!   `FR-C2d`, `FR-C2j`).
//! - [`NODE_SERVICE`]: the transport service name of the node API.
//!
//! The value types of the platform driver (`CommandSpec`, `ExecEvent`, `PtySize`, `EnvInfo`,
//! `ListeningPort` and the rest of `ember_platform::types`) stay in ember-platform, because its exec,
//! PTY, environment and ports code takes and returns them. They are part of the wire, so [`wire`]
//! re-exports them and a unit reads the whole message set from here.

#[cfg(feature = "node-client")]
pub mod client;
pub mod editor;
pub mod enrol_seal;
pub mod keystore;
pub mod socks5;
pub mod wire;

pub use wire::*;

/// Transport service name of the node API (`FR-N5`). Versioned with the API's major version.
pub const NODE_SERVICE: &str = "ember-node";
