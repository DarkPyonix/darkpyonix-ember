//! Ember's network driver (INTENT D58, SPEC `FR-D2`): one crate, one module per layer.
//!
//! - [`transport`]: the one interface through which all Ember code reaches the network (SPEC
//!   `FR-N5`), with its backend (feature `letify`) and an in-memory fake. Always built.
//! - [`Network`]: what a unit is given to reach the network (SPEC `FR-D2`): the transport, its
//!   admission gate and the hub behind one type. Always built.
//! - [`hub`] (feature `hub`): the darkpyonix.dev hub client (SPEC `FR-N2`).
//! - [`transfer`] (feature `transfer`): file transfer between the user's devices (SPEC
//!   `FR-F1`..`FR-F10`).
//! - [`node_proto`] (feature `node-proto`): what ember-server and ember-node share to talk to each
//!   other besides the work wire: the JSON types the server keeps from the node API and the
//!   enrolment seal (SPEC `FR-D1`, #1182).
//! - [`keystore`] (feature `keystore`): secret keys in the OS keystore, with a file fallback (SPEC
//!   `FR-S13`). Every unit keeps its key with it.
//! - [`work`] (feature `work`): the work ember-server sends to ember-node, its protobuf schema
//!   and framing (SPEC `FR-X9a`..`FR-X9g`).
//!
//! A transport library is named only under `src/transport/`
//! (`.github/scripts/checks/check-transport-isolation.sh`).

mod network;
pub mod transport;

pub use network::{AdmittedListener, Network};
#[cfg(feature = "hub")]
pub use network::HubEnrolment;
#[cfg(feature = "letify")]
pub use network::NetworkConfig;

#[cfg(any(feature = "hub", feature = "letify"))]
pub mod http_client;

#[cfg(feature = "hub")]
pub mod hub;

#[cfg(feature = "transfer")]
pub mod transfer;

#[cfg(any(feature = "work", feature = "node-proto"))]
pub mod editor_config;

#[cfg(feature = "keystore")]
pub mod keystore;

#[cfg(feature = "node-proto")]
pub mod node_proto;
#[cfg(feature = "work")]
pub mod work;
