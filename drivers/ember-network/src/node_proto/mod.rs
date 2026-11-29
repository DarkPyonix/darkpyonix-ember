//! What ember-server and ember-node share to talk to each other (SPEC `FR-D1`, `FR-X9`), behind
//! the feature `node-proto`.
//!
//! A unit never references another unit, so everything both ends need lives in the network
//! driver. The code came from ember-node in #1182 and its behaviour is unchanged; ember-node
//! re-exports it under its old paths for now. The wire is still JSON over HTTP and WebSocket;
//! the schema protocol of `FR-X9` replaces it later.
//!
//! - This module's root ([`wire`]): every request and response type of the node API.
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

pub mod editor;
pub mod enrol_seal;
pub mod keystore;
pub mod socks5;
pub mod wire;

pub use wire::*;

/// Transport service name of the node API (`FR-N5`). Versioned with the API's major version.
pub const NODE_SERVICE: &str = "ember-node";
