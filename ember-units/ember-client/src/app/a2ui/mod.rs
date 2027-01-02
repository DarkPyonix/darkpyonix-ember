//! A2UI v1.0 surfaces carried in a conversation, without any UI code.
//!
//! An agent sends UI as data: A2UI messages (`createSurface`, `updateComponents`,
//! `updateDataModel`, `deleteSurface`) in a fenced code block whose language is `a2ui`, one JSON
//! message per line or one JSON array. This module is the host-side core:
//!
//! - [`message`]: the message and component types, and parsing a block body.
//! - [`functions`]: the basic catalog's client functions, the `regex` dialect and the
//!   boolean coercion.
//! - [`pointer`]: JSON Pointer get and set on the data model.
//! - [`store`]: the surfaces of one conversation, bindings, client functions, checks, actions
//!   and the person's structure edit.
//! - [`fence`]: finding `a2ui` blocks in message text, by the same fence rules as the
//!   conversation's Markdown, and rebuilding every surface from a conversation on reopen.
//!
//! Nothing here crosses the renderer boundary, so plain `serde_json` values are fine.

pub mod fence;
pub mod functions;
pub mod message;
pub mod pointer;
pub mod store;

#[cfg(test)]
mod tests;

pub use fence::{
    ACTION_LANG, BlockError, SentAction, a2ui_blocks, is_a2ui_action_lang, is_a2ui_lang, parse_action, plain_text,
    rebuild_surfaces,
};
pub use message::{Children, Component, ComponentKind, Message, parse_block, parse_message};
pub use store::{Press, Surface, SurfaceStore, validate_components};

use std::fmt;

/// The A2UI protocol version this module reads and writes.
pub const A2UI_VERSION: &str = "1.0";

/// A readable A2UI error. `line` is 1-based within the block body when it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A2uiError {
    pub line: Option<usize>,
    pub message: String,
}

impl A2uiError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { line: None, message: message.into() }
    }

    pub fn at(line: usize, message: impl Into<String>) -> Self {
        Self { line: Some(line), message: message.into() }
    }
}

impl fmt::Display for A2uiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for A2uiError {}
