//! Ember's network driver (INTENT D58, SPEC `FR-D2`): one crate, one module per layer.
//!
//! - [`transport`]: the one interface through which all Ember code reaches the network (SPEC
//!   `FR-N5`), with its backend (feature `letify`) and an in-memory fake. Always built.
//! - [`hub`] (feature `hub`): the darkpyonix.dev hub client (SPEC `FR-N2`).
//! - [`transfer`] (feature `transfer`): file transfer between the user's devices (SPEC
//!   `FR-F1`..`FR-F10`).
//! - [`work`] (feature `work`): the work ember-server sends to ember-node, its protobuf schema
//!   and framing (SPEC `FR-X9a`..`FR-X9g`).
//!
//! A transport library is named only under `src/transport/`
//! (`.github/scripts/checks/check-transport-isolation.sh`).

pub mod transport;

#[cfg(feature = "hub")]
pub mod hub;

#[cfg(feature = "transfer")]
pub mod transfer;

#[cfg(feature = "work")]
pub mod work;
