//! What protects a received file (SPEC `FR-F1` to `FR-F16`, `FR-D2`, `INTENT.md` D24, D58).
//!
//! ember-server and ember-node both receive files, and these rules exist once, here:
//!
//! - [`names`]: file and folder name cleaning, never overwriting (`FR-F9`, `FR-F8`).
//! - [`limits`]: the size limit of an offer and how long it waits for an answer (`FR-F10`, `FR-F3`).
//! - [`mode`]: the receive mode (`FR-F9`).
//! - [`received_dir`]: which folder may hold received files (`FR-F12`).
//! - [`store`]: writing chunks, resuming, hash checks and the history (`FR-F5`, `FR-F8`, `FR-F11`).
//!
//! Each unit chooses its folder and decides who may accept. File bytes reach a node as transfer
//! work ([`crate::work`], `FR-X9d`), so this module opens no stream of its own.

pub mod limits;
pub mod mode;
pub mod names;
pub mod received_dir;
pub mod store;
