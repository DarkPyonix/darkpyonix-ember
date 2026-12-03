//! The node's own model of a terminal session: its requests, events and what it reports about
//! a session (`TermInfo`, also carried by the node's event log, `crate::jobs`). The work receiver
//! (`crate::work`) converts the terminal and event work of SPEC `FR-X9b` and `FR-X9m` from and to
//! these; nothing else carries them.

use std::collections::BTreeMap;
use std::path::PathBuf;

use ember_platform::types::{Program, PtySize};
use serde::{Deserialize, Serialize};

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

/// What started a persistent terminal session (FR-P6).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum TermOrigin {
    /// A VS Code (IDE window) terminal, task or debuggee.
    IdeVscode,
    /// The Ember editor's terminal panel or run action.
    IdeEmber,
    /// An agent's tool call.
    Agent,
    /// Started outside Ember (e.g. `darkpyonix term new` in a plain terminal, SPEC FR-P9).
    User,
}

impl TermOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            TermOrigin::IdeVscode => "ide-vscode",
            TermOrigin::IdeEmber => "ide-ember",
            TermOrigin::Agent => "agent",
            TermOrigin::User => "user",
        }
    }
}

impl std::str::FromStr for TermOrigin {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Ok(match s {
            "ide-vscode" => TermOrigin::IdeVscode,
            "ide-ember" => TermOrigin::IdeEmber,
            "agent" => TermOrigin::Agent,
            "user" => TermOrigin::User,
            other => return Err(format!("unknown origin {other:?} (ide-vscode, ide-ember, agent, user)")),
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TermState {
    Running,
    /// The process exited (or was killed).
    Exited,
}

/// One attached client.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TermClient {
    /// Unique within the session for the daemon's lifetime.
    pub client: u64,
    /// Human-readable device / window label shown in "controlled by <device>".
    pub device: String,
    /// Client kind, e.g. `vscode`, `ember_client::editor`, `agent`.
    #[serde(default)]
    pub kind: Option<String>,
    /// The client's process id on this computer, if it runs here.
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub read_only: bool,
    /// The client's own viewport size, if it reported one.
    #[serde(default)]
    pub size: Option<PtySize>,
    pub attached_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TermInfo {
    pub id: String,
    #[serde(default)]
    pub key: Option<String>,
    /// The requested title, else the program's last OSC title, else the program name.
    pub title: String,
    pub origin: TermOrigin,
    #[serde(default)]
    pub project: Option<String>,
    /// The argv actually started.
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// The session leader (the shell); `None` once finished.
    pub pid: Option<u32>,
    pub state: TermState,
    /// Exit status. Both `None` after `Exited` means unknown (the process was re-adopted after
    /// a node restart and is not the daemon's child, so its status cannot be collected).
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub size: PtySize,
    pub created_ms: u64,
    pub finished_ms: Option<u64>,
    /// Last output or input.
    pub last_activity_ms: u64,
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    pub clients: Vec<TermClient>,
    /// The client that has taken control, if any (FR-P4).
    pub controller: Option<TermClient>,
    /// A PTY keeper holds the session's PTY, so the process survives an ember node restart
    /// (best effort).
    pub survives_node_restart: bool,
    /// This session was re-adopted from a previous node run.
    pub adopted: bool,
    /// Attaching yields a screen snapshot (false for lost sessions and for finished sessions
    /// loaded from disk).
    pub has_screen: bool,
    /// The Ember session the terminal serves, if its creator named one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}
