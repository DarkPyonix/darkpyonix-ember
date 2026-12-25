//! The receive mode (SPEC `FR-F9`).
//!
//! The receiving unit checks that the sender is registered, the size and the names in every mode,
//! so auto-accept skips only the question to the user.

use std::collections::HashSet;

use crate::transport::PeerId;

/// How a device treats an incoming offer. Default: [`ReceiveMode::Ask`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ReceiveMode {
    /// Ask the user for every offer.
    #[default]
    Ask,
    /// Accept without asking from these devices, ask for the others.
    AutoAcceptFrom(HashSet<PeerId>),
    /// Refuse every offer.
    Off,
}
