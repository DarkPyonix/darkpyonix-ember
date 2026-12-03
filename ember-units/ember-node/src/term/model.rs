//! The node's own model of a terminal session's requests and events. The work receiver
//! (`crate::work`) converts the terminal work of SPEC `FR-X9b` from and to these; nothing else
//! carries them. What the node's `/events` stream reports about a session (`TermInfo`,
//! `TermClient`, `TermState`, `TermOrigin`) is in `ember_network::node_proto`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ember_network::node_proto::{TermClient, TermInfo, TermOrigin};
use ember_platform::types::{Program, PtySize};

/// What a new session runs and how it is labelled (`TermCreate`).
#[derive(Debug, Clone)]
pub struct TermCreateRequest {
    /// What to run. `None`: the login shell of the node's user (`$SHELL`, else `/bin/sh`;
    /// with `-l` on macOS, as VS Code does).
    pub program: Option<Program>,
    /// Working directory; must be inside an allowed root.
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    /// Start from an empty environment plus `env` (a client forwarding its whole environment).
    pub env_clear: bool,
    /// Initial size (default 24x80). Later the size follows the attached clients (FR-P4).
    pub size: Option<PtySize>,
    pub origin: TermOrigin,
    /// The project the session belongs to (normally the workspace folder's absolute path);
    /// listings filter on it.
    pub project: Option<String>,
    /// Display name; the program's OSC title is reported separately.
    pub title: Option<String>,
    /// Idempotency key: if a **running** session already has this key, it is returned instead
    /// of starting a new one (`created: false`). The attach-or-create primitive.
    pub key: Option<String>,
    /// Free-form labels for clients (e.g. `vscode.pid`, `vscode.mode`).
    pub tags: BTreeMap<String, String>,
    /// The Ember session the terminal serves, so a session's pane lists its own terminals.
    pub session: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TermCreateResponse {
    /// False when `key` matched a running session.
    pub created: bool,
    pub term: TermInfo,
}

/// Which sessions a listing selects (`TermList`).
#[derive(Debug, Clone, Default)]
pub struct TermListQuery {
    pub project: Option<String>,
    pub origin: Option<TermOrigin>,
    /// Only running (`true`) or only finished (`false`) sessions.
    pub running: Option<bool>,
    /// Only the terminals of this Ember session.
    pub session: Option<String>,
}

/// A session's screen without attaching (`TermSnapshotGet`).
#[derive(Debug, Clone)]
pub struct TermSnapshot {
    pub size: PtySize,
    /// Escape sequences that redraw scrollback, screen, cursor and modes on a reset terminal.
    pub data: Vec<u8>,
    /// The visible screen as plain text, one line per row (trailing blanks trimmed).
    pub text: String,
}

/// Who attaches and how (`TermAttach`).
#[derive(Debug, Clone)]
pub struct TermHello {
    pub device: String,
    pub kind: Option<String>,
    pub pid: Option<u32>,
    /// The client's viewport size.
    pub size: Option<PtySize>,
    /// Count this attach as activity, so the session takes this client's size when nobody has
    /// control. A background re-attach (e.g. restoring the terminal list) sets `false`.
    pub active: bool,
    /// Never send input (viewer).
    pub read_only: bool,
    /// Send a [`TermEvent::Snapshot`] first.
    pub snapshot: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermRefusal {
    /// Another client has control.
    Controlled,
    /// This client attached read-only.
    ReadOnly,
    /// The session is not running.
    NotRunning,
}

/// What an attached client is told.
// `Attached` is sent once per attach, so its size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEvent {
    /// First event: this client's id and the session.
    Attached { client: u64, term: TermInfo },
    /// Reset the terminal, then write `data` (scrollback, screen, cursor, modes, title).
    /// Sent once, right after `Attached`; `Output` continues exactly where it ends.
    Snapshot { size: PtySize, data: Vec<u8> },
    /// Raw PTY output.
    Output { data: Vec<u8> },
    /// The PTY size changed.
    Resized { size: PtySize },
    /// Control changed hands (`None`: released; everyone may type).
    Control { controller: Option<TermClient> },
    /// This client's input was not delivered.
    Refused { reason: TermRefusal, controller: Option<TermClient> },
    /// The set of attached clients changed.
    Clients { clients: Vec<TermClient> },
    /// The program set (or reset) its title.
    Title { title: Option<String> },
    /// The process exited; last event. Both `None`: status unknown.
    Exit { code: Option<i32>, signal: Option<i32> },
    /// Attach failed, or this client was dropped (e.g. too slow); last event.
    Error { message: String },
}
