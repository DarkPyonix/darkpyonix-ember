//! The JSON bodies and attach messages of the server's terminal routes (SPEC `FR-P3`, `FR-P6`),
//! and their conversion from and to the terminal work of `FR-X9b`. Byte payloads are base64
//! strings. These are the shapes the clients read (`ember-client`'s `terminal_stream`), kept as
//! they were when the node served them itself.

use std::collections::{BTreeMap, HashMap};

use ember_network::work as wire;
use ember_network::work::{term_create, term_event, term_input};
use ember_platform::types::{b64, Program, PtySize};
use serde::{Deserialize, Serialize};

/// What started a session (FR-P6).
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

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TermState {
    Running,
    /// The process exited (or was killed).
    Exited,
}

/// `POST /api/computers/{id}/terms`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TermCreateRequest {
    /// What to run. `None`: the login shell of the node's user.
    #[serde(default)]
    pub program: Option<Program>,
    /// Working directory; must be inside an allowed root of the node.
    pub cwd: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Start from an empty environment plus `env`.
    #[serde(default)]
    pub env_clear: bool,
    /// Initial size (default 24x80).
    #[serde(default)]
    pub size: Option<PtySize>,
    pub origin: TermOrigin,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// Attach-or-create: a running session with this key is returned instead (`created: false`).
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    /// The Ember session the terminal serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TermCreateResponse {
    /// False when `key` matched a running session.
    pub created: bool,
    pub term: TermInfo,
}

/// One attached client.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TermClient {
    pub client: u64,
    pub device: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub size: Option<PtySize>,
    pub attached_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TermInfo {
    pub id: String,
    #[serde(default)]
    pub key: Option<String>,
    pub title: String,
    pub origin: TermOrigin,
    #[serde(default)]
    pub project: Option<String>,
    pub argv: Vec<String>,
    pub cwd: String,
    pub pid: Option<u32>,
    pub state: TermState,
    /// Exit status. Both `None` after `exited` means unknown.
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub size: PtySize,
    pub created_ms: u64,
    pub finished_ms: Option<u64>,
    pub last_activity_ms: u64,
    #[serde(default)]
    pub tags: BTreeMap<String, String>,
    pub clients: Vec<TermClient>,
    pub controller: Option<TermClient>,
    pub survives_node_restart: bool,
    pub adopted: bool,
    pub has_screen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// `GET /api/computers/{id}/terms` query.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TermListQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<TermOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// `GET /api/computers/{id}/terms/{tid}/snapshot`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TermSnapshot {
    pub size: PtySize,
    #[serde(with = "b64")]
    pub data: Vec<u8>,
    pub text: String,
}

/// `POST /api/computers/{id}/terms/{tid}/control`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TermControlRequest {
    pub client: u64,
    pub take: bool,
}

/// `POST /api/computers/{id}/terms/{tid}/kill`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TermKillRequest {
    /// Default SIGHUP, escalating to SIGKILL after a grace period.
    #[serde(default)]
    pub signal: Option<i32>,
}

/// The first message a client sends on the attach WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TermHello {
    pub device: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub size: Option<PtySize>,
    /// Count this attach as activity (the session takes this client's size when nobody has
    /// control).
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub read_only: bool,
    /// Send a snapshot first (default true).
    #[serde(default = "yes")]
    pub snapshot: bool,
}

fn yes() -> bool {
    true
}

/// Client messages on the attach WebSocket after the [`TermHello`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum TermInput {
    Input {
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    Resize { size: PtySize },
    TakeControl,
    ReleaseControl,
    Kill {
        #[serde(default)]
        signal: Option<i32>,
    },
    /// Detach; never ends the session.
    Detach,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TermRefusal {
    Controlled,
    ReadOnly,
    NotRunning,
}

/// Server messages on the attach WebSocket.
// `Attached` is sent once per attach, so its size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum TermEvent {
    /// First message: this client's id and the session.
    Attached { client: u64, term: TermInfo },
    /// Reset the terminal, then write `data`. Sent once, right after `attached`.
    Snapshot {
        size: PtySize,
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    Output {
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    Resized { size: PtySize },
    Control { controller: Option<TermClient> },
    Refused { reason: TermRefusal, controller: Option<TermClient> },
    Clients { clients: Vec<TermClient> },
    Title { title: Option<String> },
    /// The process exited; last message.
    Exit { code: Option<i32>, signal: Option<i32> },
    /// Attach failed, or this client was dropped; last message.
    Error { message: String },
}

// ---------------------------------------------------------------------------------------------
// To the work wire

fn wire_size(size: PtySize) -> wire::PtySize {
    wire::PtySize { rows: size.rows.into(), cols: size.cols.into() }
}

fn wire_origin(origin: TermOrigin) -> wire::TermOrigin {
    match origin {
        TermOrigin::IdeVscode => wire::TermOrigin::IdeVscode,
        TermOrigin::IdeEmber => wire::TermOrigin::IdeEmber,
        TermOrigin::Agent => wire::TermOrigin::Agent,
        TermOrigin::User => wire::TermOrigin::User,
    }
}

impl From<TermCreateRequest> for wire::TermCreate {
    fn from(r: TermCreateRequest) -> Self {
        wire::TermCreate {
            program: r.program.map(|program| match program {
                Program::Argv(args) => term_create::Program::Argv(wire::Argv { args }),
                Program::Shell(shell) => term_create::Program::Shell(shell),
            }),
            cwd: r.cwd,
            env: r.env.into_iter().collect::<HashMap<_, _>>(),
            env_clear: r.env_clear,
            size: r.size.map(wire_size),
            origin: wire_origin(r.origin) as i32,
            project: r.project,
            title: r.title,
            key: r.key,
            tags: r.tags.into_iter().collect::<HashMap<_, _>>(),
            session: r.session,
            server_clis: None,
        }
    }
}

impl From<TermListQuery> for wire::TermList {
    fn from(q: TermListQuery) -> Self {
        wire::TermList {
            project: q.project,
            origin: q.origin.map(|origin| wire_origin(origin) as i32),
            running: q.running,
            session: q.session,
        }
    }
}

impl TermHello {
    /// The attach work for session `id`.
    pub fn work(self, id: String) -> wire::TermAttach {
        wire::TermAttach {
            id,
            device: self.device,
            kind: self.kind,
            pid: self.pid,
            size: self.size.map(wire_size),
            active: self.active,
            read_only: self.read_only,
            snapshot: Some(self.snapshot),
            from_offset: None,
            from_epoch: None,
        }
    }
}

impl TermInput {
    /// The terminal input, or `None` for [`TermInput::Detach`], which ends the relay instead.
    pub fn work(self) -> Option<term_input::Kind> {
        Some(match self {
            TermInput::Input { data } => term_input::Kind::Input(data),
            TermInput::Resize { size } => term_input::Kind::Resize(wire_size(size)),
            TermInput::TakeControl => term_input::Kind::TakeControl(wire::Empty {}),
            TermInput::ReleaseControl => term_input::Kind::ReleaseControl(wire::Empty {}),
            TermInput::Kill { signal } => term_input::Kind::Kill(signal.unwrap_or(0)),
            TermInput::Detach => return None,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// From the work wire

fn size(size: Option<wire::PtySize>) -> PtySize {
    let clamp = |value: u32| u16::try_from(value).unwrap_or(u16::MAX);
    size.map(|size| PtySize { rows: clamp(size.rows), cols: clamp(size.cols) }).unwrap_or(PtySize { rows: 0, cols: 0 })
}

fn origin(value: i32) -> TermOrigin {
    match wire::TermOrigin::try_from(value) {
        Ok(wire::TermOrigin::IdeVscode) => TermOrigin::IdeVscode,
        Ok(wire::TermOrigin::IdeEmber) => TermOrigin::IdeEmber,
        Ok(wire::TermOrigin::Agent) => TermOrigin::Agent,
        // A session with no origin the node knows was started by hand.
        Ok(wire::TermOrigin::User | wire::TermOrigin::Unspecified) | Err(_) => TermOrigin::User,
    }
}

impl From<wire::TermClient> for TermClient {
    fn from(c: wire::TermClient) -> Self {
        TermClient {
            client: c.client,
            device: c.device,
            kind: c.kind,
            pid: c.pid,
            read_only: c.read_only,
            size: c.size.map(|s| size(Some(s))),
            attached_ms: c.attached_ms,
        }
    }
}

impl From<wire::TermInfo> for TermInfo {
    fn from(t: wire::TermInfo) -> Self {
        let state = match wire::TermState::try_from(t.state) {
            Ok(wire::TermState::Running) => TermState::Running,
            _ => TermState::Exited,
        };
        let (exit_code, signal) = t.exit.map(|exit| (exit.code, exit.signal)).unwrap_or((None, None));
        TermInfo {
            id: t.id,
            key: t.key,
            title: t.title,
            origin: origin(t.origin),
            project: t.project,
            argv: t.argv,
            cwd: t.cwd,
            pid: t.pid,
            state,
            exit_code,
            signal,
            size: size(t.size),
            created_ms: t.created_ms,
            finished_ms: t.finished_ms,
            last_activity_ms: t.last_activity_ms,
            tags: t.tags.into_iter().collect(),
            clients: t.clients.into_iter().map(TermClient::from).collect(),
            controller: t.controller.map(TermClient::from),
            survives_node_restart: t.survives_node_restart,
            adopted: t.adopted,
            has_screen: t.has_screen,
            session: t.session,
        }
    }
}

impl From<wire::TermCreated> for TermCreateResponse {
    fn from(c: wire::TermCreated) -> Self {
        TermCreateResponse { created: c.created, term: TermInfo::from(c.term.unwrap_or_default()) }
    }
}

impl From<wire::TermSnapshot> for TermSnapshot {
    fn from(s: wire::TermSnapshot) -> Self {
        TermSnapshot { size: size(s.size), data: s.data, text: s.text }
    }
}

impl From<wire::TermAttached> for TermEvent {
    fn from(a: wire::TermAttached) -> Self {
        TermEvent::Attached { client: a.client, term: TermInfo::from(a.term.unwrap_or_default()) }
    }
}

impl From<term_event::Kind> for TermEvent {
    fn from(kind: term_event::Kind) -> Self {
        match kind {
            term_event::Kind::Attached(attached) => TermEvent::from(attached),
            term_event::Kind::Snapshot(snapshot) => TermEvent::Snapshot { size: size(snapshot.size), data: snapshot.data },
            term_event::Kind::Output(output) => TermEvent::Output { data: output.data },
            term_event::Kind::Resized(resized) => TermEvent::Resized { size: size(Some(resized)) },
            term_event::Kind::Control(control) => TermEvent::Control { controller: control.controller.map(TermClient::from) },
            term_event::Kind::Refused(refused) => TermEvent::Refused {
                reason: match wire::TermRefusal::try_from(refused.reason) {
                    Ok(wire::TermRefusal::Controlled) => TermRefusal::Controlled,
                    Ok(wire::TermRefusal::ReadOnly) => TermRefusal::ReadOnly,
                    _ => TermRefusal::NotRunning,
                },
                controller: refused.controller.map(TermClient::from),
            },
            term_event::Kind::Clients(clients) => {
                TermEvent::Clients { clients: clients.clients.into_iter().map(TermClient::from).collect() }
            }
            term_event::Kind::Title(title) => TermEvent::Title { title: title.title },
            term_event::Kind::Exit(exit) => TermEvent::Exit { code: exit.code, signal: exit.signal },
            term_event::Kind::Error(message) => TermEvent::Error { message },
        }
    }
}
