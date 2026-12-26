//! Computers and switching a session between them (SPEC FR-X1–FR-X3, FR-S7 v0).
//!
//! A *computer* is an ember node (`ember-units/ember-node/`) this server reaches by its transport
//! peer id ([`ember_network::transport::PeerAddr`], SPEC `FR-N1`, `FR-X9h`), with any transport
//! addresses given at registration as direct-dial hints. Every call to a node goes through the
//! server's transport dialer ([`crate::transport`]); no computer is reached by an HTTP URL, and
//! the node admits the server only if the server's peer id is on its allow-list (`FR-N3`). The
//! server itself is the implicit computer [`LOCAL`]. Each session has a *current computer*; a
//! session that was never switched has none recorded and behaves exactly as before (local, no
//! environment block).
//!
//! How an agent's tools reach the current computer (`docs/design/INTERCEPTION.md`):
//!
//! - **Codex**: the start request carries a [`RemoteExec`]; the Codex adapter registers it with
//!   `environment/add`. The exec-server URL is Codex's executor in this process ([`codex_exec`],
//!   FR-X9l), which carries out each process and file request as work on the node (FR-X9b,
//!   FR-X9j). No codex binary runs on the node (FR-A12).
//! - **Claude Code**: `CLAUDE_CODE_SHELL_PREFIX` points at the `ember-exec` shim ([`shim`]), so
//!   the Bash tool runs on the node over the work wire (FR-X9b). The shim is a separate process
//!   with no transport identity, so it speaks work frames to the bridge in this process
//!   ([`bridge`], FR-X9i) on a socket only this user can open, with a secret per launch, and the
//!   bridge forwards them to the node's `ember-work` service. Read, Edit, Write,
//!   Glob and Grep reach the node through the project mount ([`mount`]): the session's cwd is
//!   mounted here at the same path before the agent starts (when a mount mechanism is enabled,
//!   `EMBER_MOUNT`; otherwise they stay local).
//!
//! Switching (FR-X3) records the new computer, describes it with its environment, and releases the
//! session's agent process; the next message starts (natively resumes) it with the new computer.
//! The description is contributed through the session's instructions hooks
//! ([`Sessions::add_instructions_hook`]), which are evaluated at every start, so a switch
//! **replaces** it (FR-S7) rather than appending to it. A session that already ran also gets a one-time notice in front of
//! its next message: the computer changed and earlier file observations must be re-read
//! (FR-S7 v0).
//!
//! A computer can also be a project browser's network egress (FR-R1): [`Computers`] runs one
//! loopback SOCKS5 listener per such computer ([`egress`]) that forwards to the node's
//! egress work, and resolves `Egress::Computer` for the browser manager
//! ([`crate::browser::EgressResolver`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ember_network::node_proto::Health;
use ember_platform::types::EnvInfo;
use ember_network::transport::{Dialer, PeerAddr};
use ember_network::work::client::WorkClient;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::agents::{AgentKind, RemoteExec, StartRequest};
use crate::events::SessionStatus;
use crate::session::{InstructionsHook, MessageHook, PrepareHook, Sessions, StartConfigHook};
use crate::store::{now_ms, SessionRecord, Store};

pub mod api;
pub mod bridge;
pub mod codex_exec;
pub mod egress;
pub mod enrol;
pub mod fs;
pub mod fs_watch;
pub mod manager_forward;
pub mod metrics;
pub mod node_path;
pub mod mount;
pub mod observations;
pub mod ports;
pub mod schema;
pub mod shim;
pub mod status_push;
pub mod terms;
pub mod transfers;

/// Id of the implicit computer that is this server.
pub const LOCAL: &str = "local";
/// Display name of [`LOCAL`].
pub const LOCAL_NAME: &str = "this server";

/// How long a reachability probe (`/health`) may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a node's environment description may take (it probes toolchain versions).
pub const ENV_TIMEOUT: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------------------------
// Records

/// Most transport addresses a registration may give for one computer (FR-X9h).
pub const MAX_ADDRS: usize = 8;

/// A registered ember node.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Computer {
    pub id: String,
    pub name: String,
    /// The node's transport address (FR-X9h): its peer id, and the `host:port` addresses of its
    /// letify listener given at registration as `direct` hints. `None` only for a stored identity
    /// that fails revalidation (`FR-N6`): such a computer cannot be reached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer: Option<PeerAddr>,
    pub created_at: i64,
}

/// Where a client can reach a computer's own ports (FR-L18, #519): the IP of the first transport
/// address given at registration (FR-X9h) and nothing else. Never the port or the token.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComputerAddress {
    /// Registered with a transport address: its IP (IPv6 without brackets).
    Host { host: String },
    /// Registered by peer id only: reached over the transport, so it has no host.
    Peer,
    /// [`LOCAL`]: the machine this server runs on. The client knows the server by its own
    /// address; the server does not know which address that is.
    Server,
    /// A record that no longer resolves, or a stored identity that failed revalidation.
    Unknown,
}

/// The authority of an `http(s)://` URL without its user name and password, and the rest of
/// the URL up to the query or fragment.
fn split_http_url(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = if let Some(r) = url.strip_prefix("http://") {
        ("http://", r)
    } else {
        let r = url.strip_prefix("https://")?;
        ("https://", r)
    };
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let authority = authority.rsplit('@').next().unwrap_or("");
    Some((scheme, authority, path))
}

/// A URL as clients see it: without user name, password, query or fragment, which can hold
/// credentials. Anything that is not `http(s)://` is returned as it is.
pub fn url_for_clients(url: &str) -> String {
    match split_http_url(url) {
        Some((scheme, authority, path)) => format!("{scheme}{authority}{path}"),
        None => url.to_string(),
    }
}

/// `text` with every `http(s)://` or `ws(s)://` URL in it passed through [`url_for_clients`],
/// for error texts and log lines that may quote a URL (an error from a hub or a relay may name
/// the URL it failed on).
pub fn strip_urls_in_text(text: &str) -> String {
    rewrite_urls_in_text(text, url_for_clients)
}

/// `text` with the user name and password removed from every `http(s)://` or `ws(s)://` URL
/// in it, query and fragment kept. For hub errors: they quote hub pages the user must open,
/// such as `/link?code=...`, whose query carries no credential but is needed (FR-L18, #519).
pub fn strip_userinfo_in_text(text: &str) -> String {
    rewrite_urls_in_text(text, |url| match url.find("://") {
        Some(i) => {
            let (scheme, rest) = url.split_at(i + 3);
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let authority = rest[..end].rsplit('@').next().unwrap_or("");
            format!("{scheme}{authority}{}", &rest[end..])
        }
        None => url.to_string(),
    })
}

fn rewrite_urls_in_text(text: &str, clean: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = ["http://", "https://", "ws://", "wss://"]
        .iter()
        .filter_map(|p| rest.find(p))
        .min()
    {
        // A scheme that is the tail of a longer word (`xhttp://`) is left alone.
        let starts_word = rest[..i].chars().next_back().is_none_or(|c| !c.is_ascii_alphanumeric());
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | ',' | ';'))
            .unwrap_or(tail.len());
        let token = &tail[..end];
        if !starts_word {
            out.push_str(token);
        } else if let Some(ws) = token.strip_prefix("ws") {
            // Strip as http(s) and put the ws scheme back.
            let cleaned = clean(&format!("http{ws}"));
            out.push_str("ws");
            out.push_str(cleaned.strip_prefix("http").unwrap_or(&cleaned));
        } else {
            out.push_str(&clean(token));
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// What clients see for a computer, including [`LOCAL`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ComputerView {
    pub id: String,
    pub name: String,
    /// The node's peer id (hex); absent for [`LOCAL`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    pub local: bool,
    /// Where the computer's own ports are reached (FR-L18, #519).
    pub address: ComputerAddress,
}

impl ComputerView {
    pub fn local() -> Self {
        ComputerView {
            id: LOCAL.into(),
            name: LOCAL_NAME.into(),
            peer: None,
            local: true,
            address: ComputerAddress::Server,
        }
    }

    fn of(c: &Computer) -> Self {
        let address = match &c.peer {
            Some(p) => match p.direct.iter().find(|a| !a.ip().is_unspecified()) {
                Some(a) => ComputerAddress::Host { host: a.ip().to_string() },
                None => ComputerAddress::Peer,
            },
            None => ComputerAddress::Unknown,
        };
        ComputerView {
            id: c.id.clone(),
            name: c.name.clone(),
            peer: c.peer.as_ref().map(|p| p.peer.to_string()),
            local: false,
            address,
        }
    }
}

/// A computer plus what a probe found.
#[derive(Debug, Clone, Serialize)]
pub struct ComputerStatus {
    #[serde(flatten)]
    pub computer: ComputerView,
    /// `None` when not probed.
    pub reachable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<EnvInfo>,
    /// What the node announced in its description: OS and kinds of work (FR-X10a). Empty when
    /// not probed, unreachable, or not sent.
    #[serde(flatten)]
    pub about: NodeAbout,
}

/// The part of a node's description that says what the computer is (SPEC FR-X10a). Each field
/// is left out of the JSON when the node did not send it.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct NodeAbout {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<ember_network::node_proto::NodeKind>,
}

impl NodeAbout {
    pub fn of(h: &Health) -> NodeAbout {
        NodeAbout {
            os: h.os.clone(),
            os_name: h.os_name.clone(),
            os_version: h.os_version.clone(),
            arch: h.arch.clone(),
            kinds: h.kinds.clone(),
        }
    }
}

/// A session's recorded current computer.
#[derive(Debug, Clone)]
pub struct SessionComputer {
    pub computer_id: String,
    /// The computer's environment at the time of the switch.
    pub env: Option<EnvInfo>,
    /// Notice still to be delivered with the next message (FR-S7 v0).
    pub notice: Option<String>,
    pub switched_at: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum ComputerError {
    #[error("computer {0} not found")]
    NotFound(String),
    #[error("session {0} not found")]
    SessionNotFound(String),
    #[error("session {0} is mid-turn; switch computers when the turn is over")]
    Busy(String),
    #[error("computer {0} is unreachable: {1}")]
    Unreachable(String, String),
    #[error("computer {0} is the current computer of {1} session(s)")]
    InUse(String, usize),
    #[error("computer {0} is the browser egress of project(s) {1:?}; change their egress first")]
    EgressInUse(String, Vec<String>),
    #[error("{0}")]
    BadRequest(String),
    /// A registration without a peer id (FR-X9h): every computer is reached by its peer id.
    #[error("a computer is registered by its peer id; give peer (64 hex characters)")]
    MissingPeerId,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<rusqlite::Error> for ComputerError {
    fn from(e: rusqlite::Error) -> Self {
        ComputerError::Other(e.into())
    }
}

// ---------------------------------------------------------------------------------------------
// Registry (SQLite)

/// The fixed refusal text for a second computer with an already registered peer id (names no
/// other computer).
pub const DUPLICATE_PEER: &str = "a computer with this peer id is already registered";

/// The start of the refusal text when this server has no transport to reach a computer with.
pub const NO_TRANSPORT: &str = "this server has no transport";

/// The start and end of the refusal text for a name another computer has.
const NAME_TAKEN_START: &str = "a computer named ";
const NAME_TAKEN_END: &str = " already exists";

/// The typed `code` of a registration refusal, so that a client tells them apart without reading
/// the text: `peer_id_missing` (no peer id given), `peer_already_registered` (another computer
/// has this peer id), `name_taken` (another computer has this name) and `transport_off` (this
/// server has no transport). `None` for any other error.
pub fn register_refusal_code(e: &ComputerError) -> Option<&'static str> {
    match e {
        ComputerError::MissingPeerId => Some("peer_id_missing"),
        ComputerError::BadRequest(m) if m == DUPLICATE_PEER => Some("peer_already_registered"),
        ComputerError::BadRequest(m) if m.starts_with(NAME_TAKEN_START) && m.ends_with(NAME_TAKEN_END) => Some("name_taken"),
        ComputerError::BadRequest(m) if m.starts_with(NO_TRANSPORT) => Some("transport_off"),
        _ => None,
    }
}

/// Backfill `computers.peer_id` from `peer_json` during [`schema::PEER_ID_UNIQUE_MIGRATION`]
/// (#640). Rows whose `peer_json` does not parse as a canonical `PeerAddr` (`FR-N6`) are skipped,
/// and any pre-existing duplicate `peer_id` (possible on databases created before #637) is
/// reported with a warning and left with `peer_id = NULL` rather than failing the migration.
pub(crate) fn backfill_peer_ids(conn: &rusqlite::Connection) -> rusqlite::Result< Vec<(String, String)> > {
    let mut stmt = conn.prepare(
        "SELECT id, peer_json FROM computers WHERE peer_json IS NOT NULL ORDER BY created_at, id",
    )?;
    let rows: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut duplicates: Vec<(String, String)> = Vec::new();
    for (id, peer_json) in rows {
        let Ok(addr) = serde_json::from_str::<PeerAddr>(&peer_json) else {
            continue;
        };
        let peer_id = addr.peer.to_string();
        if let Some(first_id) = seen.get(&peer_id) {
            tracing::warn!(
                computer = %id,
                first_computer = %first_id,
                peer = %peer_id,
                "existing computer row duplicates peer id of an earlier computer; leaving peer_id unset on the duplicate row"
            );
            duplicates.push((id, peer_id));
            continue;
        }
        conn.execute(
            "UPDATE computers SET peer_id = ?1 WHERE id = ?2",
            params![peer_id, id],
        )?;
        seen.insert(peer_id, id);
    }
    Ok(duplicates)
}

/// Test hook (SPEC FR-C2c, mutation M8): called by `Registry::insert_with` with the peer id
/// being inserted, after the duplicate check and before the INSERT, while the store connection
/// is still held. Only the test `fr_c2_the_duplicate_check_and_the_insert_share_one_hold` sets
/// it, under `HOOK_TEST_LOCK`; it is `None` otherwise and then does nothing.
#[cfg(test)]
pub(crate) static AFTER_DUP_CHECK: std::sync::Mutex<Option<AfterDupCheckHook>> =
    std::sync::Mutex::new(None);

/// The hook [`AFTER_DUP_CHECK`] holds.
#[cfg(test)]
pub(crate) type AfterDupCheckHook = Arc<dyn Fn(&ember_network::transport::PeerId) + Send + Sync>;

/// Computers and each session's current computer, in the main [`Store`]'s database (tables
/// from store migration 3, [`schema::MIGRATION`]).
pub struct Registry {
    store: Arc<Store>,
}

impl Registry {
    /// The registry over the server's store (shares its connection, like `accounts`).
    pub fn new(store: Arc<Store>) -> Registry {
        Registry { store }
    }

    /// A registry over its own in-memory store (tests).
    pub fn open_in_memory() -> anyhow::Result<Registry> {
        Ok(Registry { store: Arc::new(Store::open_in_memory()?) })
    }

    /// A computer reached over the transport at `peer` (FR-X9h).
    pub fn insert_peer(&self, name: &str, peer: &PeerAddr) -> Result<Computer, ComputerError> {
        let c = Computer {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            peer: Some(peer.clone()),
            created_at: now_ms(),
        };
        let peer_json = c.peer.as_ref().map(serde_json::to_string).transpose().map_err(anyhow::Error::from)?;
        let peer_id = c.peer.as_ref().map(|p| p.peer.to_string());
        // One hold of the connection for the duplicate check and the INSERT, so two concurrent
        // registrations of one peer id cannot both pass the check.
        let conn = self.store.conn();
        if let Some(new_peer) = c.peer.as_ref().map(|p| p.peer) {
            let new_peer_str = new_peer.to_string();
            let indexed_dup: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM computers WHERE peer_id = ?1 LIMIT 1",
                    params![new_peer_str],
                    |r| r.get(0),
                )
                .optional()?;
            if indexed_dup.is_some() {
                return Err(ComputerError::BadRequest(DUPLICATE_PEER.into()));
            }
            // Fallback for rows inserted directly in tests without populating `peer_id`.
            let mut stmt = conn.prepare(
                "SELECT peer_json FROM computers WHERE peer_id IS NULL AND peer_json IS NOT NULL",
            )?;
            let stored = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
            // Only the PeerId is compared, never the address list. A row whose stored identity
            // no longer parses carries no usable peer id (see `row_to_computer`) and is skipped.
            let dup = stored
                .iter()
                .filter_map(|j| serde_json::from_str::<PeerAddr>(j).ok())
                .any(|p| p.peer == new_peer);
            if dup {
                return Err(ComputerError::BadRequest(DUPLICATE_PEER.into()));
            }
        }
        #[cfg(test)]
        if let Some(p) = c.peer.as_ref() {
            // Clone the hook out so its own mutex is not held while it runs.
            let hook = AFTER_DUP_CHECK.lock().unwrap().clone();
            if let Some(h) = hook {
                h(&p.peer);
            }
        }
        let res = conn.execute(
            "INSERT INTO computers (id, name, created_at, peer_json, peer_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![c.id, c.name, c.created_at, peer_json, peer_id],
        );
        match res {
            Ok(_) => Ok(c),
            Err(rusqlite::Error::SqliteFailure(e, msg))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                if msg.as_deref().is_some_and(|m| m.contains("peer_id")) {
                    return Err(ComputerError::BadRequest(DUPLICATE_PEER.into()));
                }
                if let Some(ref pid) = peer_id {
                    let dup: Option<i64> = conn
                        .query_row(
                            "SELECT 1 FROM computers WHERE peer_id = ?1 LIMIT 1",
                            params![pid],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if dup.is_some() {
                        return Err(ComputerError::BadRequest(DUPLICATE_PEER.into()));
                    }
                }
                Err(ComputerError::BadRequest(format!("{NAME_TAKEN_START}{name:?}{NAME_TAKEN_END}")))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn get(&self, id: &str) -> Result<Option<Computer>, ComputerError> {
        let conn = self.store.conn();
        Ok(conn
            .query_row(
                "SELECT id, name, created_at, peer_json FROM computers WHERE id = ?1",
                params![id],
                row_to_computer,
            )
            .optional()?)
    }

    pub fn list(&self) -> Result<Vec<Computer>, ComputerError> {
        let conn = self.store.conn();
        let mut stmt =
            conn.prepare("SELECT id, name, created_at, peer_json FROM computers ORDER BY name")?;
        let rows = stmt.query_map([], row_to_computer)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Remove a computer no session is on. Returns false if it did not exist.
    pub fn remove(&self, id: &str) -> Result<bool, ComputerError> {
        let conn = self.store.conn();
        let users: i64 = conn.query_row(
            "SELECT COUNT(*) FROM session_computer WHERE computer_id = ?1",
            params![id],
            |r| r.get(0),
        )?;
        if users > 0 {
            return Err(ComputerError::InUse(id.to_string(), users as usize));
        }
        drop(conn);
        // Removing it would make those browsers fail to start (they never fall back to direct).
        let projects = crate::browser::egress::projects_using_computer(&self.store, id)?;
        if !projects.is_empty() {
            return Err(ComputerError::EgressInUse(id.to_string(), projects));
        }
        let mut conn = self.store.conn();
        let tx = conn.transaction()?;
        // Its project assignments go with it (FR-L4); the API pushes the affected projects.
        tx.execute("DELETE FROM project_computers WHERE computer_id = ?1", params![id])?;
        // Its editor settings overrides and last report too (FR-W7a).
        tx.execute("DELETE FROM computer_editor_settings WHERE computer_id = ?1", params![id])?;
        let removed = tx.execute("DELETE FROM computers WHERE id = ?1", params![id])? > 0;
        tx.commit()?;
        Ok(removed)
    }

    pub fn session_computer(&self, session_id: &str) -> Result<Option<SessionComputer>, ComputerError> {
        let conn = self.store.conn();
        let row = conn
            .query_row(
                "SELECT computer_id, env_json, notice, switched_at FROM session_computer
                 WHERE session_id = ?1",
                params![session_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(computer_id, env_json, notice, switched_at)| SessionComputer {
            computer_id,
            env: env_json.and_then(|j| serde_json::from_str(&j).ok()),
            notice,
            switched_at,
        }))
    }

    /// Record `computer_id` as the session's current computer, replacing any earlier record
    /// (and any undelivered notice).
    pub fn set_session_computer(
        &self,
        session_id: &str,
        computer_id: &str,
        env: Option<&EnvInfo>,
        notice: Option<&str>,
    ) -> Result<(), ComputerError> {
        let env_json = env.map(serde_json::to_string).transpose().map_err(anyhow::Error::from)?;
        self.store.conn().execute(
            "INSERT INTO session_computer (session_id, computer_id, env_json, notice, switched_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(session_id) DO UPDATE SET computer_id = ?2, env_json = ?3, notice = ?4,
                                                   switched_at = ?5",
            params![session_id, computer_id, env_json, notice, now_ms()],
        )?;
        Ok(())
    }

    /// The computer the user designated for the session (FR-X3), if any.
    pub fn designated(&self, session_id: &str) -> Result<Option<String>, ComputerError> {
        Ok(self
            .store
            .conn()
            .query_row(
                "SELECT computer_id FROM session_designated WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Designate a computer for the session, or clear the designation with `None`.
    pub fn set_designated(&self, session_id: &str, computer_id: Option<&str>) -> Result<(), ComputerError> {
        let conn = self.store.conn();
        match computer_id {
            Some(c) => conn.execute(
                "INSERT INTO session_designated (session_id, computer_id) VALUES (?1, ?2)
                 ON CONFLICT(session_id) DO UPDATE SET computer_id = ?2",
                params![session_id, c],
            )?,
            None => conn.execute("DELETE FROM session_designated WHERE session_id = ?1", params![session_id])?,
        };
        Ok(())
    }

    /// Every session with a recorded current computer, as `session id -> computer id` (FR-X7b).
    /// A session without a row runs on [`LOCAL`].
    pub fn session_placements(&self) -> Result<std::collections::BTreeMap<String, String>, ComputerError> {
        let conn = self.store.conn();
        let mut st = conn.prepare("SELECT session_id, computer_id FROM session_computer")?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<std::collections::BTreeMap<_, _>, _>>()?;
        Ok(rows)
    }

    /// The working folder of every session whose computer is this one: no `session_computer`
    /// row, or [`LOCAL`] (SPEC `FR-W4e`). Each folder once, in no particular order.
    pub fn local_session_folders(&self) -> Result<Vec<String>, ComputerError> {
        let conn = self.store.conn();
        let mut st = conn.prepare(
            "SELECT DISTINCT s.cwd FROM sessions s
             LEFT JOIN session_computer c ON c.session_id = s.id
             WHERE c.computer_id IS NULL OR c.computer_id = ?1",
        )?;
        let rows = st.query_map(params![LOCAL], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }

    /// Every (session, designated computer) pair, for the watcher.
    pub fn all_designated(&self) -> Result<Vec<(String, String)>, ComputerError> {
        let conn = self.store.conn();
        let mut st = conn.prepare("SELECT session_id, computer_id FROM session_designated")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Take the pending notice, if any: it is returned once.
    pub fn take_notice(&self, session_id: &str) -> Result<Option<String>, ComputerError> {
        let mut conn = self.store.conn();
        let tx = conn.transaction()?;
        let notice: Option<String> = tx
            .query_row(
                "SELECT notice FROM session_computer WHERE session_id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        if notice.is_some() {
            tx.execute(
                "UPDATE session_computer SET notice = NULL WHERE session_id = ?1",
                params![session_id],
            )?;
        }
        tx.commit()?;
        Ok(notice)
    }
}

fn row_to_computer(r: &rusqlite::Row<'_>) -> rusqlite::Result<Computer> {
    let peer_json: Option<String> = r.get(3)?;
    let peer = match peer_json {
        // Every stored identity is re-validated (FR-N6): a non-canonical or small-order key
        // written before that rule is refused and logged, and the computer loses its peer
        // address so it cannot be dialed or matched against a revocation by an alias.
        Some(j) => match serde_json::from_str::<PeerAddr>(&j) {
            Ok(p) => Some(p),
            Err(e) => {
                let id: String = r.get(0)?;
                tracing::warn!(computer = %id, "refusing stored peer address: {e}");
                None
            }
        },
        None => None,
    };
    Ok(Computer {
        id: r.get(0)?,
        name: r.get(1)?,
        peer,
        created_at: r.get(2)?,
    })
}

// ---------------------------------------------------------------------------------------------
// Talking to a computer

/// The part of a node the registry needs; implemented by [`RemoteNode`] and by fakes.
#[async_trait]
pub trait NodeApi: Send + Sync {
    async fn health(&self) -> anyhow::Result<Health>;
    async fn env(&self) -> anyhow::Result<EnvInfo>;
    /// SHA-256 of the file at `path` on this computer, or [`observations::FileState::Missing`]
    /// (FR-S7). Fakes without files keep the default, which makes the file count as changed.
    async fn file_state(&self, _path: &str) -> anyhow::Result<observations::FileState> {
        anyhow::bail!("file hashing is not supported")
    }
}

/// A registered computer's node over the transport: its health as a fresh `Describe` (FR-X10a),
/// its environment as `Describe { environment: true }` work (FR-X9n), file hashes as file work
/// (FR-X9j).
pub struct RemoteNode {
    pub work: WorkClient,
}

#[async_trait]
impl NodeApi for RemoteNode {
    async fn health(&self) -> anyhow::Result<Health> {
        Ok(health_of(self.work.describe_now().await?))
    }

    async fn env(&self) -> anyhow::Result<EnvInfo> {
        let description = self.work.environment().await?;
        ember_network::work::environment::decode(description)
            .ok_or_else(|| anyhow::anyhow!("node described no environment"))
    }

    async fn file_state(&self, path: &str) -> anyhow::Result<observations::FileState> {
        let read = ember_network::work::FsRead { path: path.into(), offset: 0, len: Some(0), hash: true };
        match self.work.fs_read(read).await {
            Ok(r) => r
                .head
                .sha256
                .map(observations::FileState::Hash)
                .ok_or_else(|| anyhow::anyhow!("node returned no hash")),
            Err(e) if e.code() == Some(ember_network::work::RefusalCode::NotFound) => {
                Ok(observations::FileState::Missing)
            }
            Err(e) => Err(e.into()),
        }
    }
}

/// A node's health from its description (SPEC FR-X10a): a node that answers is healthy; what it
/// does not send stays empty, and a kind this server does not know is left out.
pub fn health_of(d: ember_network::work::NodeDescription) -> Health {
    use ember_network::node_proto::NodeKind;
    use ember_network::work::NodeKind as Wire;
    let some = |s: String| (!s.is_empty()).then_some(s);
    let kinds = d
        .kinds
        .iter()
        .filter_map(|k| match Wire::try_from(*k).ok()? {
            Wire::CommonAgent => Some(NodeKind::CommonAgent),
            Wire::ComputerUse => Some(NodeKind::ComputerUse),
            Wire::MobileUse => Some(NodeKind::MobileUse),
            Wire::BrowserUse => Some(NodeKind::BrowserUse),
            _ => None,
        })
        .collect();
    Health {
        ok: true,
        version: d.node_version,
        os: some(d.os),
        os_name: d.os_name,
        os_version: d.os_version,
        arch: some(d.arch),
        kinds,
    }
}

/// This server as a computer: always reachable, described the way a node describes itself.
pub struct LocalNode {
    pub roots: Vec<PathBuf>,
}

#[async_trait]
impl NodeApi for LocalNode {
    async fn health(&self) -> anyhow::Result<Health> {
        // This machine described as an ember-node on it describes itself (FR-X10a), read through
        // the platform driver: the server names no other unit (FR-D1).
        let (os_name, os_version) = ember_platform::machine::os_name_version();
        Ok(Health {
            ok: true,
            version: env!("CARGO_PKG_VERSION").into(),
            os: Some(std::env::consts::OS.to_string()),
            os_name,
            os_version,
            arch: Some(std::env::consts::ARCH.to_string()),
            kinds: vec![ember_network::node_proto::NodeKind::CommonAgent],
        })
    }

    async fn env(&self) -> anyhow::Result<EnvInfo> {
        Ok(ember_platform::envinfo::describe(self.roots.clone()).await)
    }

    async fn file_state(&self, path: &str) -> anyhow::Result<observations::FileState> {
        let p = PathBuf::from(path);
        match tokio::task::spawn_blocking(move || ember_platform::fs::sha256_file(&p)).await? {
            Ok(h) => Ok(observations::FileState::Hash(h)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(observations::FileState::Missing),
            Err(e) => Err(e.into()),
        }
    }
}

/// This machine's node as the composing binary hands it to the server (SPEC FR-D1 process
/// structure). The server never links the node: it reaches it through this.
pub trait LocalComputer: Send + Sync {
    /// The node's work, handed over in memory ([`WorkClient::in_process`]).
    fn work(&self) -> WorkClient;

    /// Makes `folder` an allowed root of the node (SPEC `FR-W4e`: the working folder of a
    /// session on this computer). False when the node does not take it (it does not exist, it
    /// is a filesystem root, or it is one of the node's denied paths).
    fn allow_folder(&self, folder: &std::path::Path) -> bool;
}

/// Starts this machine's node; see [`Computers::set_local_start`]. It is given the opener its
/// shims call this server's CLIs through, when this server serves them.
pub type LocalStart =
    Arc<dyn Fn(Option<crate::api::tools::server_cli::LocalCalls>) -> anyhow::Result<Arc<dyn LocalComputer>> + Send + Sync>;

/// True for an id that is safe as one path segment: only `[A-Za-z0-9._-]`, not empty, no `..`,
/// not `.`, at most 64 bytes.
pub fn valid_computer_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id != "."
        && !id.contains("..")
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Opens an API handle for a computer; `None` is [`LOCAL`].
pub type Connector =
    Arc<dyn Fn(Option<&Computer>) -> anyhow::Result<Arc<dyn NodeApi>> + Send + Sync>;

/// The peer address `c` is dialed at (FR-X9h): its peer id with the transport addresses given at
/// registration. A computer whose stored identity failed revalidation has none.
pub fn peer_addr(c: &Computer) -> anyhow::Result<PeerAddr> {
    c.peer.clone().ok_or_else(|| {
        anyhow::anyhow!("computer {} has no valid peer id, so it cannot be reached; enrol it again", c.name)
    })
}

/// The server's dialer, or the error that this server has no transport to reach `c` with.
fn need_dialer<'a>(c: &Computer, dialer: Option<&'a Dialer>) -> anyhow::Result<&'a Dialer> {
    dialer.ok_or_else(|| {
        anyhow::anyhow!(
            "computer {} is reached over the transport, but this server has none (set {}=1)",
            c.name,
            crate::transport::ENABLE_ENV
        )
    })
}

/// The work client of `c` (FR-X9b): its work wire over the server's transport (FR-X9h). Without
/// a transport no computer is reachable.
pub fn work_client(c: &Computer, dialer: Option<&Dialer>) -> anyhow::Result<WorkClient> {
    let peer = peer_addr(c)?;
    Ok(WorkClient::new(need_dialer(c, dialer)?.clone(), peer))
}

/// The real connector without a transport: [`LocalNode`] (roots = `$HOME`) for this server; every
/// registered computer is unreachable.
pub fn default_connector() -> Connector {
    connector(None)
}

/// The real connector: [`RemoteNode`] for nodes (the transport through `dialer`),
/// [`LocalNode`] (roots = `$HOME`) for this server.
pub fn connector(dialer: Option<Dialer>) -> Connector {
    Arc::new(move |c: Option<&Computer>| -> anyhow::Result<Arc<dyn NodeApi>> {
        match c {
            Some(c) => Ok(Arc::new(RemoteNode { work: work_client(c, dialer.as_ref())? })),
            None => Ok(Arc::new(LocalNode {
                roots: std::env::var_os("HOME").map(PathBuf::from).into_iter().collect(),
            })),
        }
    })
}

// ---------------------------------------------------------------------------------------------
// What the agent is told

/// The replaceable environment block for a computer (FR-X3). Given to the agent as
/// system-level instructions at every start; a switch replaces it.
pub fn env_description(name: &str, env: &EnvInfo) -> String {
    let mut out = String::new();
    out.push_str("# Current computer\n");
    out.push_str(&format!(
        "You are working on the computer \"{name}\" (hostname {}). Every file path, the working \
         directory, environment variables and every command refer to this computer. This \
         description replaces any earlier description of a computer.\n",
        env.hostname
    ));
    let os = env.os_version.clone().unwrap_or_else(|| env.os.clone());
    match &env.kernel {
        Some(k) => out.push_str(&format!("- OS: {os}, {} (kernel {k})\n", env.arch)),
        None => out.push_str(&format!("- OS: {os}, {}\n", env.arch)),
    }
    let mut who = Vec::new();
    if let Some(u) = &env.user {
        who.push(format!("user {u}"));
    }
    if let Some(h) = &env.home {
        who.push(format!("home {}", h.display()));
    }
    if let Some(s) = &env.shell {
        who.push(format!("login shell {s}"));
    }
    if !who.is_empty() {
        out.push_str(&format!("- {}\n", who.join(", ")));
    }
    if !env.roots.is_empty() {
        let roots: Vec<String> = env.roots.iter().map(|r| r.display().to_string()).collect();
        out.push_str(&format!("- Accessible roots: {}\n", roots.join(", ")));
    }
    if !env.toolchains.is_empty() {
        let tools: Vec<String> = env
            .toolchains
            .iter()
            .map(|(name, t)| match &t.version {
                Some(v) => format!("{name} ({v})"),
                None => name.clone(),
            })
            .collect();
        out.push_str(&format!("- Toolchains: {}\n", tools.join(", ")));
    }
    out
}

/// The one-time notice after a switch (FR-S7 v0).
pub fn switch_notice(from: &str, to: &str) -> String {
    format!(
        "[Ember system notice] This session is now working on \"{to}\" (moved from \"{from}\"). \
         File contents, directory listings, processes and command output you observed earlier \
         came from \"{from}\" and may differ here: re-read any file before editing it, and re-run \
         commands whose results you rely on. Use the current computer description, not the \
         earlier one."
    )
}

// ---------------------------------------------------------------------------------------------
// The service

/// The computer a [`switch_notice`] says observations came from.
fn notice_origin(notice: &str) -> Option<String> {
    let rest = notice.split("(moved from \"").nth(1)?;
    Some(rest.split("\")").next()?.to_string())
}

/// Result of a switch.
#[derive(Debug, Clone, Serialize)]
pub struct SwitchOutcome {
    pub session_id: String,
    pub previous: ComputerView,
    pub computer: ComputerView,
    /// False when the session was already on that computer (nothing happened).
    pub changed: bool,
    /// The notice queued for the next message, if the session had already run.
    pub notice: Option<String>,
    /// The new environment block.
    pub env_description: String,
}

/// A session's current computer, for clients.
#[derive(Debug, Clone, Serialize)]
pub struct CurrentComputer {
    pub session_id: String,
    pub computer: ComputerView,
    /// True when nothing is recorded (the session never switched; it runs locally).
    pub implicit: bool,
    pub switched_at: Option<i64>,
    pub env_description: Option<String>,
    pub notice_pending: bool,
    /// The computer the user designated for the session (FR-X3), read-only for clients.
    pub designated_computer_id: Option<String>,
}

/// Told about every move [`Computers::reconcile`] makes: the switch, and whether it was a fall
/// back from the designated computer to the main server (true) or a return (false).
pub type MoveListener = Arc<dyn Fn(&SwitchOutcome, bool) + Send + Sync>;

/// Called with a computer's id right after its row is created ([`Computers::register`]), so the computer gets its editor settings at enrolment (FR-W7a).
/// It runs on the caller's thread and must not block.
pub type RegisterListener = Arc<dyn Fn(&str) + Send + Sync>;

pub struct Computers {
    registry: Registry,
    connector: Connector,
    /// Absolute path of the `ember-exec` shim for Claude Code sessions.
    shim: Option<PathBuf>,
    /// Codex's executors, by session id, each with the computer id it sends work to.
    codex_executors: Mutex<HashMap<String, (String, codex_exec::CodexExecutor)>>,
    /// Project mounts for Claude Code's file tools, when enabled ([`Computers::enable_mounts`]).
    /// The project mounts and the `ember-exec` shim's control socket (none on Windows).
    mounts: std::sync::OnceLock<(Arc<mount::ProjectMounts>, Option<mount::CtlSocket>)>,
    /// The server's transport dialer, through which every computer is reached (`None`: no
    /// transport, so no computer is reachable).
    dialer: Option<Dialer>,
    /// The `ember-exec` shim's channel to nodes (FR-X9i), started on first use.
    bridge: Mutex<Option<bridge::ExecBridge>>,
    /// Where the bridge's socket goes ([`Computers::set_runtime_dir`]); `None`: the runtime dir of
    /// the data dir the environment names.
    runtime_dir: Mutex<Option<PathBuf>>,
    /// Browser egress listeners (loopback SOCKS5 → node work), by computer id.
    egress: Mutex<HashMap<String, egress::EgressListener>>,
    /// Manager forwards the owner opened (loopback port to a node's DarkPyonix manager, FR-X12a),
    /// by computer id.
    manager_forwards: Mutex<HashMap<String, ember_network::work::client::ManagerForward>>,
    /// Consecutive probes that must disagree with a session's computer before it moves (FR-X3).
    debounce: std::sync::atomic::AtomicU32,
    /// Seconds between probes of designated computers (FR-X3).
    watch_secs: std::sync::atomic::AtomicU64,
    /// Per session: how many consecutive probes wanted a move (FR-X3 debounce).
    flap: Mutex<HashMap<String, u32>>,
    /// Called after the watcher moved a session (FR-X3), so teams can tell the leader (#82).
    move_listeners: Mutex<Vec<MoveListener>>,
    /// Called after a computer is registered (FR-W7a).
    register_listeners: Mutex<Vec<RegisterListener>>,
    /// This machine's in-process node, started on first use of the local computer
    /// (FR-W4, #455). Dropping it closes the loopback port.
    /// Starts this machine's node, as the composing binary hands it (SPEC FR-D1); `None`: this
    /// server runs without one, and the local computer's node routes answer that.
    local_start: Mutex<Option<LocalStart>>,
    local: Mutex<Option<Arc<dyn LocalComputer>>>,
    /// The session folders the local node already took as roots (FR-W4e).
    local_folders: Mutex<std::collections::HashSet<String>>,
    /// One work client per registered computer, with the peer it was made for, so clones share
    /// the node's description (FR-X9j). Dropped when the computer is removed; replaced when its
    /// peer changes.
    works: Mutex<HashMap<String, (PeerAddr, WorkClient)>>,
    /// The CLIs registered on this server as nodes call them, once served
    /// ([`Computers::serve_server_clis`]).
    server_clis: std::sync::OnceLock<Arc<crate::api::tools::server_cli::ServerClis>>,
    /// The run record (FR-L18.11): every command run for a session's agent is recorded there.
    runs: std::sync::OnceLock<Arc<crate::runs::Runs>>,
}

/// Probes in a row that must agree before a fallback or return happens (FR-X3).
pub const DEFAULT_DEBOUNCE: u32 = 2;
/// How often designated computers are probed.
pub const WATCH_INTERVAL: Duration = Duration::from_secs(10);

/// Fallback probe count and interval in seconds from `EMBER_FALLBACK_PROBES` and
/// `EMBER_FALLBACK_INTERVAL_SECS` values; unset or invalid (or zero) values keep the defaults (FR-X3).
fn fallback_env() -> (u32, u64) {
    parse_fallback(
        std::env::var("EMBER_FALLBACK_PROBES").ok().as_deref(),
        std::env::var("EMBER_FALLBACK_INTERVAL_SECS").ok().as_deref(),
    )
}

pub fn parse_fallback(probes: Option<&str>, interval_secs: Option<&str>) -> (u32, u64) {
    let p = probes.and_then(|v| v.trim().parse::<u32>().ok()).filter(|v| *v > 0).unwrap_or(DEFAULT_DEBOUNCE);
    let i = interval_secs
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(WATCH_INTERVAL.as_secs());
    (p, i)
}

impl Computers {
    pub fn new(registry: Registry, connector: Connector) -> Arc<Computers> {
        Self::with_shim(registry, connector, None)
    }

    pub fn with_shim(registry: Registry, connector: Connector, shim: Option<PathBuf>) -> Arc<Computers> {
        Self::with_transport(registry, connector, shim, None)
    }

    /// With the server's transport dialer, so registered computers can be reached: every node
    /// client, the relay and the shim bridge dial through it. `connector` should be [`connector`]`(dialer)` (or a fake).
    pub fn with_transport(
        registry: Registry,
        connector: Connector,
        shim: Option<PathBuf>,
        dialer: Option<Dialer>,
    ) -> Arc<Computers> {
        if let Some(d) = &dialer {
            if let Ok(existing) = registry.list() {
                for c in existing {
                    if let Some(addr) = &c.peer {
                        d.transport().allow_peer(addr.peer);
                        if !addr.is_empty() {
                            d.transport().add_peer_addr(addr.clone());
                        }
                    }
                }
            }
        }
        Arc::new(Computers {
            registry,
            connector,
            shim,
            codex_executors: Mutex::new(HashMap::new()),
            mounts: std::sync::OnceLock::new(),
            dialer,
            bridge: Mutex::new(None),
            runtime_dir: Mutex::new(None),
            egress: Mutex::new(HashMap::new()),
            manager_forwards: Mutex::new(HashMap::new()),
            debounce: std::sync::atomic::AtomicU32::new(fallback_env().0),
            watch_secs: std::sync::atomic::AtomicU64::new(fallback_env().1),
            flap: Mutex::new(HashMap::new()),
            move_listeners: Mutex::new(Vec::new()),
            register_listeners: Mutex::new(Vec::new()),
            local_start: Mutex::new(None),
            local: Mutex::new(None),
            local_folders: Mutex::new(Default::default()),
            works: Mutex::new(HashMap::new()),
            server_clis: std::sync::OnceLock::new(),
            runs: std::sync::OnceLock::new(),
        })
    }

    /// Serve the CLIs registered on this server to the nodes: every work client of a
    /// computer carries their process hook from now on, the `ember-exec` bridge offers them, the
    /// streams nodes open on the work connections this server dialed are their calls, and the
    /// local node calls them in this process. Call it once, before the first work is sent.
    pub fn serve_server_clis(self: &Arc<Self>, clis: Arc<crate::api::tools::server_cli::ServerClis>) {
        if let Some(dialer) = &self.dialer {
            dialer.accept_incoming(ember_network::work::SERVICE, clis.incoming(Arc::downgrade(self)));
        }
        if self.server_clis.set(clis).is_err() {
            tracing::warn!("the server CLIs were already served");
        }
    }

    /// `client` of computer `id` with the server CLIs' process hook, when they are served.
    fn hooked(&self, id: &str, client: WorkClient) -> WorkClient {
        match self.server_clis.get() {
            Some(clis) => client.with_process_hook(clis.hook(id)),
            None => client,
        }
    }

    /// Mount Claude Code sessions' project directories from their computers (before
    /// [`Computers::install`]). Starts the shim's control socket in `sockets`, else in the
    /// per-user socket directory (SPEC FR-D3a; tests give their own).
    pub fn enable_mounts(&self, mounts: Arc<mount::ProjectMounts>, sockets: Option<&std::path::Path>) -> anyhow::Result<()> {
        let ctl = mount::CtlSocket::start(Arc::downgrade(&mounts), sockets)?;
        self.mounts.set((mounts, ctl)).map_err(|_| anyhow::anyhow!("project mounts already enabled"))
    }

    pub fn mounts(&self) -> Option<&Arc<mount::ProjectMounts>> {
        self.mounts.get().map(|(m, _)| m)
    }

    /// Unmount every project (server shutdown).
    pub async fn shutdown(&self) {
        if let Some(m) = self.mounts() {
            m.shutdown().await;
        }
    }

    /// Mount (or release) the session's project directory for its next agent start: a Claude
    /// Code or ACP session on a node gets its cwd mounted here; on this server it needs none.
    ///
    /// Returns the directory the agent runs in when it is not the record's cwd: where the mounter
    /// placed the project (ProjFS on a Windows server, FR-X8), `None` for a mount at the node's
    /// path or none at all. Without a project mount such a session on a node is refused (FR-X1):
    /// its file tools would otherwise act on this server's disk.
    pub async fn prepare_start(&self, rec: &SessionRecord) -> anyhow::Result<Option<std::path::PathBuf>> {
        // Claude Code's own file tools need the project here. An ACP agent's file and shell tools
        // go through the ACP client methods (served on the computer), but its other built-in
        // tools (search, LSP, …) read the cwd directly, so it gets the same mount.
        if !matches!(rec.agent, AgentKind::ClaudeCode | AgentKind::Acp(_)) {
            return Ok(None);
        }
        let computer = match self.registry.session_computer(&rec.id)? {
            Some(sc) => self.resolve(&sc.computer_id)?,
            None => None,
        };
        match (computer, self.mounts()) {
            (Some(c), Some(mounts)) => {
                let at = mounts.acquire(&rec.id, &c, std::path::Path::new(&rec.cwd)).await?;
                Ok(Some(at).filter(|at| at != std::path::Path::new(&rec.cwd)))
            }
            // Fail safe: never run the agent with local file tools for another computer.
            (Some(c), None) => {
                tracing::warn!(session = %rec.id, computer = %c.name, "refusing a start on another computer: no project mount");
                Err(mount::MountError::Unavailable { computer: c.name.clone(), reason: mount::unavailable_reason() }.into())
            }
            (None, Some(mounts)) => {
                mounts.release(&rec.id).await;
                Ok(None)
            }
            (None, None) => Ok(None),
        }
    }

    /// The transport dialer, if this server has a transport.
    pub fn dialer(&self) -> Option<&Dialer> {
        self.dialer.as_ref()
    }

    /// The project mount's way to reach a computer's files: its work client (the transport
    /// through this server's dialer, FR-X9j), with the mount's per-request deadline. For
    /// [`mount::ProjectMounts::from_env`].
    pub fn node_fs(&self) -> mount::NodeFsConnector {
        mount::node_fs(self.dialer.clone())
    }

    /// Hands this server the start of this machine's node (SPEC FR-D1 process structure): the
    /// binary that composes the server and the node calls it before serving. The node starts on
    /// first use, or at once with [`Computers::start_local`].
    pub fn set_local_start(&self, start: LocalStart) {
        *self.local_start.lock().unwrap() = Some(start);
    }

    /// This machine's node, started on the first call.
    pub fn start_local(&self) -> Result<Arc<dyn LocalComputer>, ComputerError> {
        let local = {
            let mut slot = self.local.lock().unwrap();
            match slot.as_ref() {
                Some(local) => local.clone(),
                None => {
                    let start = self.local_start.lock().unwrap().clone().ok_or_else(|| {
                        ComputerError::BadRequest("this server runs without the local computer's node".into())
                    })?;
                    let local = start(self.server_clis.get().map(|clis| clis.local_calls()))?;
                    *slot = Some(local.clone());
                    local
                }
            }
        };
        self.allow_local_session_folders(local.as_ref());
        Ok(local)
    }

    /// SPEC `FR-W4e`: the working folder of every session on this computer is an allowed root
    /// of its node. Run each time the local node is handed out, so a session created or switched
    /// back since the last use is covered, and every session after a restart. A folder the node
    /// took is not offered again; one it did not take (it does not exist yet) is offered again
    /// next time.
    fn allow_local_session_folders(&self, local: &dyn LocalComputer) {
        let folders = match self.registry.local_session_folders() {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!("reading the local session folders failed: {e}");
                return;
            }
        };
        let mut taken = self.local_folders.lock().unwrap();
        for folder in folders {
            if taken.contains(&folder) {
                continue;
            }
            if local.allow_folder(std::path::Path::new(&folder)) {
                tracing::info!(folder = %folder, "local computer: session folder allowed");
                taken.insert(folder);
            }
        }
    }

    /// The work client of computer `id` (FR-X9b, FR-X9j): this machine's node in memory for
    /// [`LOCAL`] (SPEC FR-D1), else the work wire over the transport, one client per computer.
    /// Every process it starts is offered the server CLIs once they are served.
    pub fn work(&self, id: &str) -> Result<WorkClient, ComputerError> {
        if id == LOCAL {
            return Ok(self.hooked(LOCAL, self.start_local()?.work()));
        }
        let c = self.resolve(id)?.ok_or_else(|| ComputerError::BadRequest(format!("unknown computer {id}")))?;
        let peer = peer_addr(&c)?;
        let mut works = self.works.lock().unwrap();
        if let Some((cached, client)) = works.get(&c.id) {
            if *cached == peer {
                return Ok(self.hooked(&c.id, client.clone()));
            }
        }
        let client = work_client(&c, self.dialer.as_ref())?;
        works.insert(c.id.clone(), (peer, client.clone()));
        Ok(self.hooked(&c.id, client))
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Register this service's hooks on `sessions`: the environment block as an instructions
    /// hook, the remote executor / shell shim as a start-config hook, and the FR-S7 notice as a
    /// message hook.
    pub fn install(self: &Arc<Self>, sessions: &Arc<Sessions>) {
        sessions.add_instructions_hook(self.instructions_hook());
        sessions.add_prepare_hook(self.prepare_hook());
        {
            let this = Arc::downgrade(self);
            sessions.add_end_hook(Arc::new(move |session: &str| {
                if let Some(this) = this.upgrade() {
                    this.stop_codex_executor(session);
                }
            }));
        }
        sessions.add_start_config_hook(self.start_hook());
        sessions.add_message_hook(self.message_hook());
        {
            // FR-X3: fall back to the main server when a designated computer is lost, and return.
            let (this, sessions) = (Arc::downgrade(self), Arc::downgrade(sessions));
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(
                    this.upgrade().map(|c| c.fallback_settings().1).unwrap_or(WATCH_INTERVAL.as_secs()),
                ));
                loop {
                    tick.tick().await;
                    let (Some(c), Some(s)) = (this.upgrade(), sessions.upgrade()) else { break };
                    let Ok(pairs) = c.registry.all_designated() else { continue };
                    for (sid, _) in pairs {
                        if let Err(e) = c.reconcile(&s, &sid).await {
                            tracing::warn!(session = %sid, "computer fallback failed: {e:#}");
                        }
                    }
                }
            });
        }
        if let Some(mounts) = self.mounts() {
            // Unmount projects whose sessions' agents are gone (idle release, exit, deletion).
            let (mounts, sessions) = (Arc::downgrade(mounts), Arc::downgrade(sessions));
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(30));
                loop {
                    tick.tick().await;
                    let (Some(m), Some(s)) = (mounts.upgrade(), sessions.upgrade()) else { break };
                    m.sweep(|id| {
                        let s = s.clone();
                        async move { s.is_live(&id).await }
                    })
                    .await;
                }
            });
        }
    }

    /// Adds a listener called with the id of every computer registered from now on (FR-W7a).
    pub fn add_register_listener(&self, listener: RegisterListener) {
        self.register_listeners.lock().unwrap().push(listener);
    }

    fn registered(&self, id: &str) {
        let listeners = self.register_listeners.lock().unwrap().clone();
        for l in listeners {
            l(id);
        }
    }

    /// Register a node by its peer address (FR-X9h, `FR-N1`): its peer id and, optionally, the
    /// `host:port` addresses of its letify listener as `direct` hints (at most [`MAX_ADDRS`]).
    /// The node must list this server's peer id among its allowed peers (`FR-N3`).
    /// No token is stored or sent: the node admits this server by its peer id alone.
    pub fn register(&self, name: &str, peer: &PeerAddr) -> Result<Computer, ComputerError> {
        let name = name.trim();
        if name.is_empty() || name == LOCAL || name == LOCAL_NAME {
            return Err(ComputerError::BadRequest(format!("invalid computer name {name:?}")));
        }
        if peer.direct.len() > MAX_ADDRS {
            return Err(ComputerError::BadRequest(format!("at most {MAX_ADDRS} transport addresses")));
        }
        let Some(dialer) = &self.dialer else {
            return Err(ComputerError::BadRequest(format!(
                "{NO_TRANSPORT}; set {}=1 to register computers",
                crate::transport::ENABLE_ENV
            )));
        };
        let c = self.registry.insert_peer(name, peer)?;
        dialer.transport().allow_peer(peer.peer);
        if !peer.is_empty() {
            dialer.transport().add_peer_addr(peer.clone());
        }
        self.registered(&c.id);
        Ok(c)
    }

    pub fn remove(&self, id: &str) -> Result<(), ComputerError> {
        if id == LOCAL {
            return Err(ComputerError::BadRequest("the local computer cannot be removed".into()));
        }
        let existing = self.registry.get(id)?;
        let existing_peer = existing.as_ref().and_then(|c| c.peer.as_ref()).map(|p| p.peer);
        if !self.registry.remove(id)? {
            return Err(ComputerError::NotFound(id.to_string()));
        }
        if let (Some(c), Some(dialer)) = (existing, &self.dialer) {
            if let Some(peer) = &c.peer {
                dialer.disconnect(&peer.peer);
                dialer.transport().revoke_peer(peer.peer);
            }
        }
        self.codex_executors.lock().unwrap().retain(|_, (computer, _)| computer != id);
        self.works.lock().unwrap().remove(id);
        if let (Some(c), Some(b)) = (existing_peer, self.bridge.lock().unwrap().as_ref()) {
            b.revoke_peer(&c);
        }
        self.egress.lock().unwrap().remove(id);
        self.manager_forwards.lock().unwrap().remove(id);
        Ok(())
    }

    /// The runtime dir (FR-A11) the shim bridge's socket goes in (FR-X9i). Without it, the runtime
    /// dir of the data dir the environment names.
    pub fn set_runtime_dir(&self, dir: PathBuf) {
        *self.runtime_dir.lock().unwrap() = Some(dir);
    }

    /// Records the commands run for sessions' agents in `runs` from now on (FR-L18.11).
    pub fn set_runs(&self, runs: Arc<crate::runs::Runs>) {
        let _ = self.runs.set(runs);
    }

    /// The proxy URL through which a browser egresses from computer `id` (FR-R1): `None` for
    /// [`LOCAL`] (direct), else `socks5://127.0.0.1:<port>` of this computer's loopback listener,
    /// started on first use and kept until the computer is removed or the server stops.
    pub fn egress_proxy(&self, id: &str) -> Result<Option<String>, ComputerError> {
        let Some(c) = self.resolve(id)? else {
            return Ok(None);
        };
        let mut listeners = self.egress.lock().unwrap();
        if let Some(l) = listeners.get(&c.id) {
            return Ok(Some(l.proxy_url()));
        }
        let l = egress::EgressListener::start(work_client(&c, self.dialer.as_ref())?)?;
        let url = l.proxy_url();
        tracing::info!(computer = %c.name, "browser egress listener on {url}");
        listeners.insert(c.id.clone(), l);
        Ok(Some(url))
    }

    /// Resolve an id ([`LOCAL`] or a registered computer).
    fn resolve(&self, id: &str) -> Result<Option<Computer>, ComputerError> {
        if id == LOCAL {
            return Ok(None);
        }
        match self.registry.get(id)? {
            Some(c) => Ok(Some(c)),
            None => Err(ComputerError::NotFound(id.to_string())),
        }
    }

    fn view(&self, id: &str) -> ComputerView {
        match self.registry.get(id) {
            Ok(Some(c)) => ComputerView::of(&c),
            _ if id == LOCAL => ComputerView::local(),
            // A record pointing at a removed computer cannot happen (remove refuses); show the id.
            _ => ComputerView {
                id: id.into(),
                name: id.into(),
                peer: None,
                local: false,
                address: ComputerAddress::Unknown,
            },
        }
    }

    /// Probe one computer: a fresh `Describe` (FR-X10a), and its environment when `with_env`.
    async fn probe(&self, c: Option<&Computer>, with_env: bool) -> ComputerStatus {
        let view = c.map(ComputerView::of).unwrap_or_else(ComputerView::local);
        let api = match (self.connector)(c) {
            Ok(api) => api,
            Err(e) => return unreachable_status(view, e.to_string()),
        };
        let health = match tokio::time::timeout(PROBE_TIMEOUT, api.health()).await {
            Ok(Ok(h)) => h,
            Ok(Err(e)) => return unreachable_status(view, format!("{e:#}")),
            Err(_) => return unreachable_status(view, "health check timed out".into()),
        };
        if !health.ok {
            return unreachable_status(view, "node reports it is not healthy".into());
        }
        let mut status = ComputerStatus {
            computer: view,
            reachable: Some(true),
            error: None,
            about: NodeAbout::of(&health),
            version: Some(health.version),
            env: None,
        };
        if with_env {
            match tokio::time::timeout(ENV_TIMEOUT, api.env()).await {
                Ok(Ok(env)) => status.env = Some(env),
                Ok(Err(e)) => status.error = Some(strip_urls_in_text(&format!("env: {e:#}"))),
                Err(_) => status.error = Some("env timed out".into()),
            }
        }
        status
    }

    /// Every computer, [`LOCAL`] first; reachability probed concurrently when `probe`.
    pub async fn list(&self, probe: bool) -> Result<Vec<ComputerStatus>, ComputerError> {
        let computers = self.registry.list()?;
        if !probe {
            let mut out = vec![not_probed(ComputerView::local())];
            out.extend(computers.iter().map(|c| not_probed(ComputerView::of(c))));
            return Ok(out);
        }
        let local = self.probe(None, false);
        let nodes = futures::future::join_all(computers.iter().map(|c| self.probe(Some(c), false)));
        let (local, nodes) = futures::join!(local, nodes);
        let mut out = vec![local];
        out.extend(nodes);
        Ok(out)
    }

    /// One computer with its health and environment.
    pub async fn status(&self, id: &str) -> Result<ComputerStatus, ComputerError> {
        let c = self.resolve(id)?;
        Ok(self.probe(c.as_ref(), true).await)
    }

    pub fn current(&self, sessions: &Sessions, session_id: &str) -> Result<CurrentComputer, ComputerError> {
        let rec = sessions
            .store()
            .session(session_id)?
            .ok_or_else(|| ComputerError::SessionNotFound(session_id.to_string()))?;
        let designated_computer_id = self.registry.designated(&rec.id)?;
        Ok(match self.registry.session_computer(&rec.id)? {
            None => CurrentComputer {
                session_id: rec.id,
                computer: ComputerView::local(),
                implicit: true,
                switched_at: None,
                env_description: None,
                notice_pending: false,
                designated_computer_id,
            },
            Some(sc) => {
                let view = self.view(&sc.computer_id);
                CurrentComputer {
                    session_id: rec.id,
                    env_description: sc.env.as_ref().map(|e| env_description(&view.name, e)),
                    computer: view,
                    implicit: false,
                    switched_at: Some(sc.switched_at),
                    notice_pending: sc.notice.is_some(),
                    designated_computer_id,
                }
            }
        })
    }

    /// Make `computer_id` the session's current computer (FR-X3).
    ///
    /// Refuses while the session is mid-turn, or when the computer is unreachable. On success the
    /// session's agent process is released so the next message starts it on the new computer
    /// with the new environment block; a session that already ran gets the FR-S7 notice.
    pub async fn switch(
        &self,
        sessions: &Arc<Sessions>,
        session_id: &str,
        computer_id: &str,
    ) -> Result<SwitchOutcome, ComputerError> {
        let rec = sessions
            .store()
            .session(session_id)?
            .ok_or_else(|| ComputerError::SessionNotFound(session_id.to_string()))?;
        if matches!(rec.status, SessionStatus::Running | SessionStatus::WaitingForApproval) {
            return Err(ComputerError::Busy(session_id.to_string()));
        }
        let target = self.resolve(computer_id)?;
        let target_view = target.as_ref().map(ComputerView::of).unwrap_or_else(ComputerView::local);
        let current = self.registry.session_computer(session_id)?;
        let previous_view = match &current {
            Some(sc) => self.view(&sc.computer_id),
            None => ComputerView::local(),
        };

        // Already there (and described): nothing to do.
        if let Some(sc) = &current {
            if let (true, Some(env)) = (sc.computer_id == target_view.id, &sc.env) {
                return Ok(SwitchOutcome {
                    session_id: session_id.to_string(),
                    env_description: env_description(&target_view.name, env),
                    previous: previous_view,
                    computer: target_view,
                    changed: false,
                    notice: None,
                });
            }
        }

        let status = self.probe(target.as_ref(), true).await;
        if status.reachable != Some(true) {
            return Err(ComputerError::Unreachable(
                target_view.name.clone(),
                status.error.unwrap_or_default(),
            ));
        }
        let env = status.env.ok_or_else(|| {
            ComputerError::Unreachable(
                target_view.name.clone(),
                status.error.clone().unwrap_or_else(|| "no environment".into()),
            )
        })?;
        let description = env_description(&target_view.name, &env);
        let moved = previous_view.id != target_view.id;
        // Only an agent that has already worked somewhere has observations to invalidate.
        // A notice still undelivered means the agent has not looked since an earlier switch: its
        // observations come from the computer that notice names, not from the one just left.
        let observed = match current.as_ref().and_then(|sc| sc.notice.as_deref()) {
            Some(pending) => notice_origin(pending),
            None => Some(previous_view.name.clone()),
        };
        let pending = current.as_ref().and_then(|sc| sc.notice.as_deref()).is_some();
        let notice = (moved && rec.native_id.is_some())
            .then(|| observed.filter(|o| *o != target_view.name))
            .flatten();
        // FR-S7: hash the files the agent saw on both computers so only changed ones are flagged.
        // Without a comparison (a notice still undelivered, no files, a computer that cannot be
        // hashed) the v0 notice applies.
        let comparison = match (&notice, pending) {
            (Some(_), false) => {
                let events = sessions.store().events_after(session_id, 0)?;
                let paths = observations::observed_paths(&events);
                if paths.is_empty() {
                    None
                } else {
                    let prev = self.resolve(&previous_view.id).ok().and_then(|c| (self.connector)(c.as_ref()).ok());
                    let next = (self.connector)(target.as_ref()).ok();
                    match (prev, next) {
                        (Some(a), Some(b)) => {
                            let before = observations::hash_all(a.as_ref(), &paths).await;
                            let after = observations::hash_all(b.as_ref(), &paths).await;
                            Some(observations::compare(&paths, &before, &after))
                        }
                        _ => None,
                    }
                }
            }
            _ => None,
        };
        let notice = notice.map(|o| match &comparison {
            Some(c) => observations::switch_notice_with(&o, &target_view.name, c),
            None => switch_notice(&o, &target_view.name),
        });
        self.registry.set_session_computer(session_id, &target_view.id, Some(&env), notice.as_deref())?;
        // FR-X7b: clients keep which computer each session runs on.
        sessions.publish(crate::session::Push::SessionComputer {
            session_id: session_id.to_string(),
            computer_id: target_view.id.clone(),
        });
        // The next message starts the agent with the new computer (and natively resumes it).
        sessions.release(session_id).await.map_err(|e| ComputerError::Other(anyhow::anyhow!("{e:#}")))?;
        // Its agent is stopped, so its old project mount can go (the next start mounts anew), and
        // so can the shim secret of that launch (FR-X9i).
        if let Some(m) = self.mounts() {
            m.release(session_id).await;
        }
        self.stop_codex_executor(session_id);
        if let Some(b) = self.bridge.lock().unwrap().as_ref() {
            b.revoke_session(session_id);
        }
        tracing::info!(session = %session_id, from = %previous_view.id, to = %target_view.id, "switched computer");
        Ok(SwitchOutcome {
            session_id: session_id.to_string(),
            previous: previous_view,
            computer: target_view,
            changed: true,
            notice,
            env_description: description,
        })
    }

    /// Set the seconds between probes of designated computers (FR-X3); takes effect at the next start.
    pub fn set_watch_interval_secs(&self, secs: u64) {
        self.watch_secs.store(secs.max(1), std::sync::atomic::Ordering::SeqCst);
    }

    /// Probes that must agree, and seconds between probes (FR-X3).
    pub fn fallback_settings(&self) -> (u32, u64) {
        (
            self.debounce.load(std::sync::atomic::Ordering::SeqCst),
            self.watch_secs.load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    /// Set how many consecutive probes must agree before a fallback or return (FR-X3).
    pub fn set_debounce(&self, probes: u32) {
        self.debounce.store(probes.max(1), std::sync::atomic::Ordering::SeqCst);
    }

    /// Register a [`MoveListener`] (FR-T7, #82: the team tells the leader).
    pub fn on_move(&self, listener: MoveListener) {
        self.move_listeners.lock().unwrap().push(listener);
    }

    /// `(designated computer id, current computer id)` of a session, each `None` when nothing
    /// is recorded (FR-T7 team views, #82). Read errors count as nothing recorded.
    pub fn placement(&self, session_id: &str) -> (Option<String>, Option<String>) {
        let designated = self.registry.designated(session_id).ok().flatten();
        let current = self.registry.session_computer(session_id).ok().flatten().map(|sc| sc.computer_id);
        (designated, current)
    }

    /// Designate `computer_id` for the session, or clear it with `None` (FR-X3). The session
    /// does not move until [`Computers::reconcile`] runs (the watcher, or the caller).
    pub fn designate(&self, session_id: &str, computer_id: Option<&str>) -> Result<(), ComputerError> {
        if let Some(id) = computer_id {
            if id != LOCAL && self.registry.get(id)?.is_none() {
                return Err(ComputerError::NotFound(id.to_string()));
            }
        }
        self.flap.lock().unwrap().remove(session_id);
        self.registry.set_designated(session_id, computer_id)
    }

    /// Move a session with a designated computer to where it belongs (FR-X3): onto the
    /// designated computer while it answers, onto the main server while it does not. A move
    /// needs [`Computers::set_debounce`] consecutive probes that agree, so a flapping
    /// connection does not bounce the session. Returns the switch when one happened. A session
    /// without a designation never moves; a mid-turn session waits for the next probe.
    pub async fn reconcile(
        &self,
        sessions: &Arc<Sessions>,
        session_id: &str,
    ) -> Result<Option<SwitchOutcome>, ComputerError> {
        let Some(designated) = self.registry.designated(session_id)? else {
            return Ok(None);
        };
        let here = self
            .registry
            .session_computer(session_id)?
            .map(|sc| sc.computer_id)
            .unwrap_or_else(|| LOCAL.to_string());
        let up = designated == LOCAL || {
            let c = self.resolve(&designated)?;
            self.probe(c.as_ref(), false).await.reachable == Some(true)
        };
        let want = if up { designated } else { LOCAL.to_string() };
        if want == here {
            self.flap.lock().unwrap().remove(session_id);
            return Ok(None);
        }
        let seen = {
            let mut f = self.flap.lock().unwrap();
            let n = f.entry(session_id.to_string()).or_insert(0);
            *n += 1;
            *n
        };
        if seen < self.debounce.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(None);
        }
        match self.switch(sessions, session_id, &want).await {
            Ok(out) => {
                self.flap.lock().unwrap().remove(session_id);
                let fell_back = !up;
                let listeners = self.move_listeners.lock().unwrap().clone();
                for l in listeners {
                    l(&out, fell_back);
                }
                Ok(Some(out))
            }
            Err(ComputerError::Busy(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Environment for a Claude Code process whose Bash tool runs through `ember-exec` on the
    /// node of computer `computer_id` (named `name`): a registered computer's over the transport,
    /// or [`LOCAL`]'s in memory (FR-L18.11: every session's shell tool runs on a node).
    fn claude_env(&self, session: &str, computer_id: &str, name: &str, env: Option<&EnvInfo>) -> anyhow::Result<Vec<(String, String)>> {
        let shim = self.shim.as_ref().ok_or_else(|| {
            anyhow::anyhow!("the ember-exec shim was not found; set EMBER_EXEC_BIN to run Claude Code on {name}")
        })?;
        anyhow::ensure!(shim.is_absolute(), "EMBER_EXEC_BIN must be an absolute path");
        // The shim has no transport identity: it reaches the node through the server's bridge,
        // with a secret of its own (FR-X9i). No node URL or token goes into its environment.
        let target = match self.resolve(computer_id)? {
            Some(c) => bridge::BridgeTarget::Peer(peer_addr(&c)?),
            None => bridge::BridgeTarget::Local(self.work(LOCAL)?),
        };
        let (address, secret) = self.bridge_grant(session, computer_id, target)?;
        let mut vars = vec![
            ("CLAUDE_CODE_SHELL_PREFIX".to_string(), shim.to_string_lossy().into_owned()),
            (shim::ENV_BRIDGE.to_string(), address),
            (shim::ENV_SECRET.to_string(), secret),
        ];
        if let Some(sh) = env.and_then(|e| e.shell.clone()) {
            vars.push((shim::ENV_REMOTE_SHELL.to_string(), sh));
        }
        Ok(vars)
    }

    /// Loopback URL of a new Codex executor for the launch of `rec` on `c`, sending work that
    /// serves that session; it replaces the session's earlier executor, which stops. `env` is the
    /// computer's recorded environment, which the executor reports to codex.
    fn codex_executor_url(&self, rec: &SessionRecord, computer_id: &str, env: Option<&EnvInfo>) -> anyhow::Result<String> {
        let work = self.work(computer_id)?.serving(rec.agent.as_str(), rec.id.clone());
        let runs = self.runs.get().map(|runs| runs.recorder(&rec.id));
        let e = codex_exec::CodexExecutor::start(work, env.cloned(), runs)?;
        let url = e.url().to_string();
        self.codex_executors.lock().unwrap().insert(rec.id.clone(), (computer_id.to_string(), e));
        Ok(url)
    }

    /// The session's Codex executor stops: the session switched computer or ended.
    fn stop_codex_executor(&self, session: &str) {
        self.codex_executors.lock().unwrap().remove(session);
    }

    /// The bridge's address and a fresh secret for `session`'s launch that reaches `target`,
    /// starting the bridge on first use (FR-X9i). The session's earlier secret is void.
    fn bridge_grant(&self, session: &str, computer_id: &str, target: bridge::BridgeTarget) -> anyhow::Result<(String, String)> {
        if matches!(target, bridge::BridgeTarget::Peer(_)) && self.dialer.is_none() {
            anyhow::bail!("computer {computer_id} is reached over the transport, but this server has none");
        }
        let mut bridge = self.bridge.lock().unwrap();
        if bridge.is_none() {
            let dialer = self.dialer.clone();
            let dir = self.runtime_dir.lock().unwrap().clone().unwrap_or_else(|| {
                crate::runtime_dir::runtime_dir(&crate::runtime_dir::data_dir_from_vars(|name| std::env::var_os(name)))
            });
            *bridge = Some(bridge::ExecBridge::start(
                dialer,
                &dir,
                self.server_clis.get().cloned(),
                self.runs.get().cloned(),
            )?);
        }
        let b = bridge.as_ref().expect("started above");
        Ok((b.address().to_string(), b.grant(session, computer_id, target)))
    }

    /// The environment block for a session's current computer (FR-X3), or `None` when the
    /// session never switched or the computer was not described. Evaluated at every start, so a
    /// switch replaces the block.
    pub fn instructions(&self, rec: &SessionRecord) -> anyhow::Result<Option<String>> {
        let Some(sc) = self.registry.session_computer(&rec.id)? else {
            return Ok(None);
        };
        let Some(env) = sc.env.as_ref() else {
            return Ok(None);
        };
        let computer = self.resolve(&sc.computer_id)?;
        let name = computer.as_ref().map(|c| c.name.as_str()).unwrap_or(LOCAL_NAME);
        Ok(Some(env_description(name, env)))
    }

    /// Route the agent's tools to a session's current computer: Codex's executor or the
    /// Claude Code shell shim. The environment block is [`Computers::instructions`].
    pub fn configure_start(&self, rec: &SessionRecord, req: &mut StartRequest) -> anyhow::Result<()> {
        // Every session's commands are recorded, on this server's computer too (FR-L18.11).
        req.runs = self.runs.get().map(|runs| runs.recorder(&rec.id));
        // A session that never switched is on this server's computer.
        let sc = self.registry.session_computer(&rec.id)?;
        if let Some(sc) = &sc {
            req.env.push(("EMBER_COMPUTER_ID".into(), sc.computer_id.clone()));
        }
        let computer_id = sc.as_ref().map(|sc| sc.computer_id.clone()).unwrap_or_else(|| LOCAL.to_string());
        let env = sc.as_ref().and_then(|sc| sc.env.as_ref());
        let computer = self.resolve(&computer_id)?;
        // Claude Code's and Codex's shell tools always run on a node, this server's own included,
        // so the server carries out (and records) every command (FR-L18.11).
        match rec.agent {
            AgentKind::ClaudeCode => {
                let name = computer.as_ref().map(|c| c.name.clone()).unwrap_or_else(|| LOCAL_NAME.to_string());
                req.env.extend(self.claude_env(&rec.id, &computer_id, &name, env)?);
                if computer.is_some() {
                    if let Some((_, Some(ctl))) = self.mounts.get() {
                        req.env.push((mount::ENV_CTL.into(), ctl.path.to_string_lossy().into_owned()));
                    }
                    // A mount placed in a directory of its own (ProjFS): the shim sends the node's
                    // path, not the placed one, as the command's directory (FR-X8).
                    if let Some(m) = self.mounts() {
                        let placed = m.placed_roots(&rec.id);
                        if !placed.is_empty() {
                            req.env.push((shim::ENV_MOUNT_ROOTS.into(), shim::encode_mount_roots(&placed)?));
                        }
                    }
                }
                return Ok(());
            }
            AgentKind::Codex => {
                req.remote = Some(RemoteExec {
                    environment_id: format!("ember-{computer_id}"),
                    exec_server_url: self.codex_executor_url(rec, &computer_id, env)?,
                });
                return Ok(());
            }
            _ => {}
        }
        let Some(c) = computer else {
            return Ok(());
        };
        match rec.agent {
            AgentKind::ClaudeCode | AgentKind::Codex => {}
            AgentKind::Antigravity => {
                anyhow::bail!("Antigravity sessions cannot run on another computer yet")
            }
            #[cfg(any(test, feature = "scripted-agent"))]
            AgentKind::Scripted => {}
            AgentKind::Unknown(name) => anyhow::bail!("unknown agent {} cannot be started", name.as_str()),
            // ACP agents ask the client (Ember) to read/write files and run commands; the ACP
            // adapter serves those requests as work on this computer's node (FR-X9b, FR-X9j),
            // over the transport.
            AgentKind::Acp(_) => {
                // The session's own client, so the commands it runs are offered the server CLIs.
                let work = self.work(&c.id)?.serving(rec.agent.as_str(), rec.id.clone());
                req.computer = Some(crate::agents::RemoteComputer { work });
            }
        }
        Ok(())
    }

    fn instructions_hook(self: &Arc<Self>) -> InstructionsHook {
        let this = self.clone();
        Arc::new(move |rec: &SessionRecord| match this.instructions(rec) {
            Ok(text) => text,
            Err(e) => {
                // The start-config hook reads the same record and fails the start on error.
                tracing::warn!(session = %rec.id, "describing the session's computer failed: {e:#}");
                None
            }
        })
    }

    fn prepare_hook(self: &Arc<Self>) -> PrepareHook {
        let this = self.clone();
        Arc::new(move |rec: SessionRecord| {
            let this = this.clone();
            Box::pin(async move { this.prepare_start(&rec).await })
        })
    }

    fn start_hook(self: &Arc<Self>) -> StartConfigHook {
        let this = self.clone();
        Arc::new(move |rec: &SessionRecord, req: &mut StartRequest| this.configure_start(rec, req))
    }

    fn message_hook(self: &Arc<Self>) -> MessageHook {
        let this = self.clone();
        Arc::new(move |session_id: &str| {
            let switched = match this.registry.take_notice(session_id) {
                Ok(n) => n,
                Err(e) => {
                    tracing::warn!(session = %session_id, "reading computer notice failed: {e:#}");
                    None
                }
            };
            let outage = this.mounts().and_then(|m| m.outage_notice(session_id));
            match (switched, outage) {
                (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
                (a, b) => a.or(b),
            }
        })
    }
}

impl crate::browser::EgressResolver for Computers {
    fn proxy_for_computer(&self, computer_id: &str) -> anyhow::Result<Option<String>> {
        Ok(self.egress_proxy(computer_id)?)
    }
}

fn unreachable_status(computer: ComputerView, error: String) -> ComputerStatus {
    let error = strip_urls_in_text(&error);
    ComputerStatus { computer, reachable: Some(false), error: Some(error), version: None, env: None, about: NodeAbout::default() }
}

fn not_probed(computer: ComputerView) -> ComputerStatus {
    ComputerStatus { computer, reachable: None, error: None, version: None, env: None, about: NodeAbout::default() }
}

/// Where the `ember-exec` shim is: `EMBER_EXEC_BIN`, else next to the running executable.
pub fn find_shim() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EMBER_EXEC_BIN") {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join("ember-exec");
    candidate.is_file().then_some(candidate)
}

#[cfg(test)]
mod tests {
    #[test]
    fn fr_x9h_a_serialised_computer_carries_its_peer_and_no_url_or_token() {
        let peer = ember_network::transport::SecretKey::generate().peer_id();
        let c = Computer {
            id: "c".into(),
            name: "n".into(),
            peer: Some(PeerAddr::new(peer)),
            created_at: 0,
        };
        let json = serde_json::to_value(&c).unwrap();
        assert!(json.get("url").is_none(), "{json}");
        assert!(json.get("token").is_none(), "{json}");
        assert_eq!(json["peer"]["peer"], peer.to_string());
        let view = serde_json::to_value(ComputerView::of(&c)).unwrap();
        assert!(view.get("url").is_none(), "{view}");
        assert_eq!(view["peer"], peer.to_string());
    }

    #[test]
    fn fr_l18_error_texts_carry_no_url_credentials() {
        let raw = "http://user:pass@host:8741/?q=1#frag";
        assert_eq!(
            strip_urls_in_text(&format!("error sending request for url ({raw}): refused; ws://u:p@h:1/events?after=3")),
            "error sending request for url (http://host:8741/): refused; ws://h:1/events"
        );
        assert_eq!(strip_urls_in_text("no url here"), "no url here");
        assert_eq!(
            strip_userinfo_in_text("open http://u:p@hub:1/link?code=AB#x"),
            "open http://hub:1/link?code=AB#x"
        );
    }

    use super::*;
    use std::collections::BTreeMap;

    /// FR-W4e: the folders are those of the sessions on this computer.
    #[test]
    fn fr_w4e_local_session_folders_are_the_sessions_on_this_computer() {
        use crate::agents::AgentKind::Scripted;
        let store = Arc::new(Store::open_in_memory().unwrap());
        let registry = Registry::new(store.clone());
        assert!(registry.local_session_folders().unwrap().is_empty());
        let here = store.create_session("p", Scripted, "/vol/a", None, "here").unwrap();
        store.create_session("p", Scripted, "/vol/a", None, "same folder").unwrap();
        let away = store.create_session("p", Scripted, "/vol/b", None, "away").unwrap();
        let back = store.create_session("q", Scripted, "/vol/c", None, "back").unwrap();
        registry.set_session_computer(&away.id, "studio", None, None).unwrap();
        registry.set_session_computer(&back.id, LOCAL, None, None).unwrap();
        let mut folders = registry.local_session_folders().unwrap();
        folders.sort();
        assert_eq!(folders, ["/vol/a", "/vol/c"], "{}", here.id);
    }

    /// FR-W4e: the local node is offered each session folder when it is handed out, a taken
    /// folder once, a refused one again.
    #[test]
    fn fr_w4e_the_local_node_gets_each_folder_once() {
        use crate::agents::AgentKind::Scripted;
        struct Probe(Mutex<Vec<String>>);
        impl LocalComputer for Probe {
            fn work(&self) -> WorkClient {
                unreachable!("the test asks for no work")
            }
            fn allow_folder(&self, folder: &std::path::Path) -> bool {
                self.0.lock().unwrap().push(folder.display().to_string());
                folder != std::path::Path::new("/missing")
            }
        }
        let store = Arc::new(Store::open_in_memory().unwrap());
        let computers = Computers::new(Registry::new(store.clone()), default_connector());
        let probe = Arc::new(Probe(Mutex::new(Vec::new())));
        let handed: Arc<dyn LocalComputer> = probe.clone();
        computers.set_local_start(Arc::new(move |_calls| Ok(handed.clone())));
        store.create_session("p", Scripted, "/vol/a", None, "a").unwrap();
        store.create_session("p", Scripted, "/missing", None, "m").unwrap();
        computers.start_local().unwrap();
        let mut first = std::mem::take(&mut *probe.0.lock().unwrap());
        first.sort();
        assert_eq!(first, ["/missing", "/vol/a"]);
        // A session made after the node started is covered at the next use; the taken folder is
        // not offered again, the refused one is.
        store.create_session("p", Scripted, "/vol/b", None, "b").unwrap();
        computers.start_local().unwrap();
        let mut second = std::mem::take(&mut *probe.0.lock().unwrap());
        second.sort();
        assert_eq!(second, ["/missing", "/vol/b"]);
    }

    #[test]
    fn fr_x10a_a_status_carries_the_announcement_and_leaves_out_what_was_not_sent() {
        let h = Health {
            ok: true,
            version: "1".into(),
            os: Some("linux".into()),
            os_name: Some("Ubuntu".into()),
            os_version: Some("24.04".into()),
            arch: Some("x86_64".into()),
            kinds: vec![ember_network::node_proto::NodeKind::CommonAgent],
        };
        let s = ComputerStatus {
            computer: ComputerView::local(),
            reachable: Some(true),
            error: None,
            version: Some("1".into()),
            env: None,
            about: NodeAbout::of(&h),
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["os"], "linux");
        assert_eq!(v["os_name"], "Ubuntu");
        assert_eq!(v["os_version"], "24.04");
        assert_eq!(v["arch"], "x86_64");
        assert_eq!(v["kinds"], serde_json::json!(["common_agent"]));
        let v = serde_json::to_value(not_probed(ComputerView::local())).unwrap();
        for key in ["os", "os_name", "os_version", "arch", "kinds"] {
            assert!(v.get(key).is_none(), "{key} in {v}");
        }
    }

    #[test]
    fn fr_x10a_health_of_a_description_copies_what_it_names_and_nothing_else() {
        use ember_network::node_proto::NodeKind;
        use ember_network::work::{NodeDescription, NodeKind as Wire};
        let d = NodeDescription {
            node_version: "0.1.0".into(),
            os: "linux".into(),
            arch: "aarch64".into(),
            os_name: Some("Ubuntu".into()),
            os_version: Some("24.04".into()),
            kinds: vec![Wire::CommonAgent as i32, Wire::Unspecified as i32, 99, Wire::BrowserUse as i32],
            ..Default::default()
        };
        let h = health_of(d);
        assert!(h.ok);
        assert_eq!(h.version, "0.1.0");
        assert_eq!((h.os.as_deref(), h.arch.as_deref()), (Some("linux"), Some("aarch64")));
        assert_eq!((h.os_name.as_deref(), h.os_version.as_deref()), (Some("Ubuntu"), Some("24.04")));
        assert_eq!(h.kinds, vec![NodeKind::CommonAgent, NodeKind::BrowserUse]);

        let bare = health_of(NodeDescription::default());
        assert_eq!(bare, Health { ok: true, ..Default::default() });
    }

    #[tokio::test]
    async fn fr_x10a_probing_the_local_computer_copies_its_health_answer() {
        let computers = Computers::new(Registry::open_in_memory().unwrap(), default_connector());
        let list = computers.list(true).await.unwrap();
        let local = &list[0];
        assert_eq!(local.computer.id, LOCAL);
        assert_eq!(local.about.os.as_deref(), Some(std::env::consts::OS));
        assert_eq!(local.about.kinds, vec![ember_network::node_proto::NodeKind::CommonAgent]);
    }

    pub(crate) fn sample_env() -> EnvInfo {
        let mut toolchains = BTreeMap::new();
        toolchains.insert(
            "cargo".to_string(),
            ember_platform::types::Toolchain { path: "/usr/bin/cargo".into(), version: Some("cargo 1.90.0".into()) },
        );
        EnvInfo {
            os: "linux".into(),
            os_version: Some("Debian GNU/Linux 13".into()),
            kernel: Some("6.12.0".into()),
            arch: "aarch64".into(),
            hostname: "pi".into(),
            user: Some("pi".into()),
            home: Some("/home/pi".into()),
            shell: Some("/bin/bash".into()),
            roots: vec!["/home/pi".into()],
            toolchains,
        }
    }

    #[test]
    fn fr_n6_stored_peer_json_is_revalidated_on_load() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let r = Registry::new(store.clone());
        let good = ember_network::transport::SecretKey::generate().peer_id();
        let put = |id: &str, name: &str, peer: &str| {
            store
                .conn()
                .execute(
                    "INSERT INTO computers (id, name, created_at, peer_json) VALUES (?1, ?2, 0, ?3)",
                    params![id, name, peer],
                )
                .unwrap();
        };
        put("a", "good", &format!(r#"{{"peer":"{}"}}"#, good.to_string().to_uppercase()));
        put("b", "identity", r#"{"peer":"0100000000000000000000000000000000000000000000000000000000000000"}"#);
        put("c", "negzero", r#"{"peer":"0100000000000000000000000000000000000000000000000000000000000080"}"#);
        // A valid row loads unchanged (re-canonicalized to lowercase); invalid ones lose the
        // identity instead of being trusted, and the rest of the list still loads.
        assert_eq!(r.get("a").unwrap().unwrap().peer.unwrap().peer, good);
        assert!(r.get("b").unwrap().unwrap().peer.is_none());
        assert!(r.get("c").unwrap().unwrap().peer.is_none());
        assert_eq!(r.list().unwrap().len(), 3);
    }

    #[test]
    fn registry_round_trip_and_unique_names() {
        let r = Registry::open_in_memory().unwrap();
        let key = || PeerAddr::new(ember_network::transport::SecretKey::generate().peer_id());
        let a = r.insert_peer("pi", &key()).unwrap();
        assert_eq!(r.get(&a.id).unwrap().unwrap(), a);
        assert!(matches!(r.insert_peer("pi", &key()), Err(ComputerError::BadRequest(_))));
        let b = r.insert_peer("mac", &key()).unwrap();
        let names: Vec<_> = r.list().unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["mac", "pi"]);
        assert!(r.remove(&b.id).unwrap());
        assert!(!r.remove(&b.id).unwrap());
    }

    #[test]
    fn peer_addressed_computer_round_trips() {
        let r = Registry::open_in_memory().unwrap();
        let peer = ember_network::transport::SecretKey::generate().peer_id();
        let addr = PeerAddr {
            peer,
            relays: vec!["https://relay.example".into()],
            direct: vec!["192.0.2.1:7777".parse().unwrap()],
        };
        let c = r.insert_peer("gpu", &addr).unwrap();
        let back = r.get(&c.id).unwrap().unwrap();
        assert_eq!(back, c);
        assert_eq!(back.peer.as_ref(), Some(&addr));
        let view = serde_json::to_value(ComputerView::of(&back)).unwrap();
        assert_eq!(view["peer"], peer.to_string());
        // Without a transport, no computer can be reached.
        assert!(work_client(&back, None).is_err());
        // FR-L18 (#519): the host is the IP of its first transport address, never the port.
        assert_eq!(view["address"], serde_json::json!({ "kind": "host", "host": "192.0.2.1" }));
        // With the colon a port always follows in JSON or an address: a random peer id can hold the digits.
        assert!(!view.to_string().contains(":7777"), "{view}");
    }

    /// FR-X9j: one work client per computer, so its node is described once; removing the computer
    /// drops it.
    #[tokio::test]
    async fn fr_x9j_work_client_is_kept_per_computer_until_removed() {
        let net = ember_network::transport::mem::MemNetwork::new();
        let dialer = Dialer::new(net.transport());
        let computers =
            Computers::with_transport(Registry::open_in_memory().unwrap(), connector(Some(dialer.clone())), None, Some(dialer));
        let node = net.transport();
        let c = computers.register("pi", &PeerAddr::new(node.peer_id())).unwrap();
        computers.work(&c.id).unwrap();
        computers.work(&c.id).unwrap();
        assert_eq!(computers.works.lock().unwrap().len(), 1, "one cached client for the computer");
        computers.remove(&c.id).unwrap();
        assert!(computers.works.lock().unwrap().is_empty(), "removing the computer drops its client");
        assert!(computers.work(&c.id).is_err());
    }

    // ---- The address clients see (FR-L18, #519) ----------------------------------------------

    fn peer_computer(direct: &[&str]) -> Computer {
        Computer {
            id: "c1".into(),
            name: "box".into(),
            peer: Some(PeerAddr {
                peer: ember_network::transport::SecretKey::generate().peer_id(),
                relays: Vec::new(),
                direct: direct.iter().map(|a| a.parse().unwrap()).collect(),
            }),
            created_at: 0,
        }
    }

    #[test]
    fn fr_l18_computer_address_is_the_ip_of_its_first_transport_address() {
        let host = |direct: &[&str]| serde_json::to_value(ComputerView::of(&peer_computer(direct))).unwrap()["address"].clone();
        assert_eq!(host(&["192.168.0.20:7000"]), serde_json::json!({ "kind": "host", "host": "192.168.0.20" }));
        assert_eq!(host(&["[fd00::2]:7000", "10.0.0.1:1"]), serde_json::json!({ "kind": "host", "host": "fd00::2" }));
        // An unspecified address says nothing about where the node is.
        assert_eq!(host(&["0.0.0.0:7000", "10.0.0.1:1"]), serde_json::json!({ "kind": "host", "host": "10.0.0.1" }));
        assert_eq!(host(&["0.0.0.0:7000"]), serde_json::json!({ "kind": "peer" }));
        assert_eq!(host(&[]), serde_json::json!({ "kind": "peer" }));
        // A stored identity that failed revalidation.
        let mut lost = peer_computer(&[]);
        lost.peer = None;
        assert_eq!(serde_json::to_value(ComputerView::of(&lost)).unwrap()["address"], serde_json::json!({ "kind": "unknown" }));
    }

    #[test]
    fn fr_l18_computer_address_never_carries_the_port() {
        let view = ComputerView::of(&peer_computer(&["192.168.0.20:8740"]));
        let v = serde_json::to_value(&view).unwrap();
        assert_eq!(v["address"], serde_json::json!({ "kind": "host", "host": "192.168.0.20" }));
        let text = v.to_string();
        // With the colon a port always follows in JSON or an address: a random peer id can hold the digits.
        for leak in [":8740", "token"] {
            assert!(!text.contains(leak), "{leak} in {text}");
        }
        // Every wrapper a client reads carries the same view, so the same holds for them.
        let status = serde_json::to_value(not_probed(view)).unwrap();
        assert_eq!(status["address"]["host"], "192.168.0.20", "ComputerStatus flattens the view");
        assert!(!status.to_string().contains(":8740"));
    }

    #[test]
    fn fr_l18_computer_address_of_the_server_itself_and_of_a_lost_record() {
        let local = serde_json::to_value(ComputerView::local()).unwrap();
        assert_eq!(local["address"], serde_json::json!({ "kind": "server" }));
        let computers = Computers::new(Registry::open_in_memory().unwrap(), default_connector());
        let lost = serde_json::to_value(computers.view("gone")).unwrap();
        assert_eq!(lost["address"], serde_json::json!({ "kind": "unknown" }));
        assert_eq!(serde_json::to_value(computers.view(LOCAL)).unwrap()["address"]["kind"], "server");
    }

    #[test]
    fn fr_c2_insert_peer_refuses_a_second_computer_with_the_same_peer_id() {
        let r = Registry::open_in_memory().unwrap();
        let id = ember_network::transport::SecretKey::generate().peer_id();
        let first = r.insert_peer("one", &PeerAddr::new(id)).unwrap();
        match r.insert_peer("two", &PeerAddr::new(id)) {
            Err(ComputerError::BadRequest(m)) => {
                assert_eq!(m, "a computer with this peer id is already registered");
                assert!(!m.contains("one"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        // The first row is unchanged and nothing was added.
        assert_eq!(r.list().unwrap().len(), 1);
        assert_eq!(r.get(&first.id).unwrap().unwrap(), first);
    }

    #[test]
    fn fr_c2_insert_peer_accepts_a_different_peer_id() {
        let r = Registry::open_in_memory().unwrap();
        let a = ember_network::transport::SecretKey::generate().peer_id();
        let b = ember_network::transport::SecretKey::generate().peer_id();
        r.insert_peer("one", &PeerAddr::new(a)).unwrap();
        r.insert_peer("two", &PeerAddr::new(b)).unwrap();
        assert_eq!(r.list().unwrap().len(), 2);
    }

    #[test]
    fn fr_c2_the_same_peer_id_with_other_addresses_is_still_a_duplicate() {
        let r = Registry::open_in_memory().unwrap();
        let id = ember_network::transport::SecretKey::generate().peer_id();
        let with_addrs = PeerAddr {
            peer: id,
            relays: vec!["https://relay.example".into()],
            direct: vec!["192.0.2.1:7777".parse().unwrap()],
        };
        r.insert_peer("one", &PeerAddr::new(id)).unwrap();
        assert!(matches!(r.insert_peer("two", &with_addrs), Err(ComputerError::BadRequest(_))));
        // And the other way round.
        let r = Registry::open_in_memory().unwrap();
        r.insert_peer("one", &with_addrs).unwrap();
        assert!(matches!(r.insert_peer("two", &PeerAddr::new(id)), Err(ComputerError::BadRequest(_))));
        assert_eq!(r.list().unwrap().len(), 1);
    }

    #[test]
    fn fr_c2_concurrent_registrations_of_one_peer_id_have_one_winner() {
        let r = Arc::new(Registry::open_in_memory().unwrap());
        let id = ember_network::transport::SecretKey::generate().peer_id();
        let wins: usize = (0..8)
            .map(|i| {
                let r = r.clone();
                std::thread::spawn(move || r.insert_peer(&format!("c{i}"), &PeerAddr::new(id)).is_ok())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap() as usize)
            .sum();
        assert_eq!(wins, 1);
        assert_eq!(r.list().unwrap().len(), 1);
    }

    #[test]
    fn fr_c2_an_unparsable_stored_peer_row_is_skipped_by_the_duplicate_check() {
        // Mutation M15: a stored row whose `peer_json` does not parse carries no peer id; it
        // must neither block a new peer id nor count as a duplicate of it.
        let store = Arc::new(Store::open_in_memory().unwrap());
        let r = Registry::new(store.clone());
        store
            .conn()
            .execute(
                "INSERT INTO computers (id, name, created_at, peer_json) VALUES ('bad', 'bad', 0, ?1)",
                params!["{not json"],
            )
            .unwrap();
        let id = ember_network::transport::SecretKey::generate().peer_id();
        r.insert_peer("fresh", &PeerAddr::new(id)).unwrap();
        match r.insert_peer("again", &PeerAddr::new(id)) {
            Err(ComputerError::BadRequest(m)) => assert_eq!(m, DUPLICATE_PEER),
            other => panic!("{other:?}"),
        }
        assert_eq!(r.list().unwrap().len(), 2);
    }

    /// Serialises tests that set [`AFTER_DUP_CHECK`]. The hook also ignores every peer id but
    /// its own, so other tests inserting concurrently are not disturbed.
    static HOOK_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn fr_c2_the_duplicate_check_and_the_insert_share_one_hold() {
        // Mutation M8: between the duplicate check and the INSERT a second registration of the
        // same peer id starts. With one hold of the store connection it blocks until the first
        // insert is done and then sees the duplicate; with two holds both would succeed.
        let _serial = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let r = Arc::new(Registry::open_in_memory().unwrap());
        let id = ember_network::transport::SecretKey::generate().peer_id();
        let (tx, rx) = std::sync::mpsc::channel::<std::thread::JoinHandle<Result<Computer, ComputerError>>>();
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook: Arc<dyn Fn(&ember_network::transport::PeerId) + Send + Sync> = {
            let r = r.clone();
            let fired = fired.clone();
            let tx = std::sync::Mutex::new(tx);
            Arc::new(move |p: &ember_network::transport::PeerId| {
                if *p != id || fired.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let r = r.clone();
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                let h = std::thread::spawn(move || {
                    let res = r.insert_peer("second", &PeerAddr::new(id));
                    let _ = done_tx.send(());
                    res
                });
                // Give the second registration time to run into the held connection. The wait
                // result is not asserted: with the correct hold it simply times out.
                let _ = done_rx.recv_timeout(std::time::Duration::from_millis(150));
                let _ = tx.lock().unwrap().send(h);
            })
        };
        *AFTER_DUP_CHECK.lock().unwrap() = Some(hook);
        let first = r.insert_peer("first", &PeerAddr::new(id));
        *AFTER_DUP_CHECK.lock().unwrap() = None;
        let second = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap().join().unwrap();
        assert!(fired.load(std::sync::atomic::Ordering::SeqCst), "the hook never ran");
        assert_eq!([first.is_ok(), second.is_ok()].iter().filter(|b| **b).count(), 1, "{first:?} {second:?}");
        let err = if first.is_err() { first } else { second };
        match err {
            Err(ComputerError::BadRequest(m)) => assert_eq!(m, DUPLICATE_PEER),
            other => panic!("{other:?}"),
        }
        let with_id = r.list().unwrap().iter().filter(|c| c.peer.as_ref().is_some_and(|p| p.peer == id)).count();
        assert_eq!(with_id, 1);
    }

    #[test]
    fn fr_c2_peer_id_unique_index_enforces_uniqueness_in_sqlite() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        assert!(crate::store::migration_position(schema::PEER_ID_UNIQUE_MIGRATION).is_some());
        let id = ember_network::transport::SecretKey::generate().peer_id();
        store
            .conn()
            .execute(
                "INSERT INTO computers (id, name, created_at, peer_json, peer_id)
                 VALUES ('c1', 'one', 0, ?1, ?2)",
                params![format!(r#"{{"peer":"{id}"}}"#), id.to_string()],
            )
            .unwrap();
        let dup = store.conn().execute(
            "INSERT INTO computers (id, name, created_at, peer_json, peer_id)
             VALUES ('c2', 'two', 0, ?1, ?2)",
            params![format!(r#"{{"peer":"{id}"}}"#), id.to_string()],
        );
        assert!(dup.is_err(), "partial UNIQUE index on computers(peer_id) must reject a second row");
    }

    #[test]
    fn fr_c2_peer_id_migration_backfills_valid_rows_skips_unparsable_and_reports_existing_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ember.db");
        let before = crate::store::migration_position(schema::PEER_ID_UNIQUE_MIGRATION).unwrap();
        let peer_a = ember_network::transport::SecretKey::generate().peer_id();
        let peer_b = ember_network::transport::SecretKey::generate().peer_id();
        {
            let mut conn = rusqlite::Connection::open(&path).unwrap();
            crate::store::migrate_up_to(&mut conn, before).unwrap();
            conn.execute(
                "INSERT INTO computers (id, name, url, token, created_at, peer_json)
                 VALUES ('url-only', 'url-only', 'http://10.0.0.2:8741', 't', 1, NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO computers (id, name, url, token, created_at, peer_json)
                 VALUES ('bad-json', 'bad-json', '', 't', 2, '{not json')",
                [],
            )
            .unwrap();
            // A weak/identity Ed25519 key is valid JSON with 64 hex chars, but FR-N6 refuses it.
            conn.execute(
                "INSERT INTO computers (id, name, url, token, created_at, peer_json)
                 VALUES ('weak-key', 'weak-key', '', 't', 3, '{\"peer\":\"0100000000000000000000000000000000000000000000000000000000000000\"}')",
                [],
            )
            .unwrap();
            // Valid uppercase peer id is canonicalized to lowercase.
            conn.execute(
                "INSERT INTO computers (id, name, url, token, created_at, peer_json)
                 VALUES ('good-a1', 'good-a1', '', 't', 4, ?1)",
                params![format!(r#"{{"peer":"{}"}}"#, peer_a.to_string().to_uppercase())],
            )
            .unwrap();
            // Pre-existing duplicate peer_a (possible before #637): must not abort migration.
            conn.execute(
                "INSERT INTO computers (id, name, url, token, created_at, peer_json)
                 VALUES ('dup-a2', 'dup-a2', '', 't', 5, ?1)",
                params![format!(r#"{{"peer":"{peer_a}"}}"#)],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO computers (id, name, url, token, created_at, peer_json)
                 VALUES ('good-b', 'good-b', '', 't', 6, ?1)",
                params![format!(r#"{{"peer":"{peer_b}"}}"#)],
            )
            .unwrap();
        }

        // Opening the store runs PEER_ID_UNIQUE_MIGRATION and all subsequent migrations without failing.
        let store = Arc::new(Store::open(&path).unwrap());
        let r = Registry::new(store.clone());

        let row_peer_id = |id: &str| -> Option<String> {
            store
                .conn()
                .query_row("SELECT peer_id FROM computers WHERE id = ?1", params![id], |row| row.get(0))
                .unwrap()
        };
        // FR-X9h: the later URL migration deletes the row registered by URL alone.
        let url_only: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM computers WHERE id = 'url-only'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(url_only, 0);
        assert_eq!(row_peer_id("bad-json"), None);
        assert_eq!(row_peer_id("weak-key"), None);
        assert_eq!(row_peer_id("good-a1").as_deref(), Some(peer_a.to_string().as_str()));
        assert_eq!(row_peer_id("dup-a2"), None, "duplicate row keeps peer_id NULL so migration succeeds");
        assert_eq!(row_peer_id("good-b").as_deref(), Some(peer_b.to_string().as_str()));

        // Direct backfill call also reports the duplicate (id, peer_id) pair when run on a pre-backfill table.
        store
            .conn()
            .execute("UPDATE computers SET peer_id = NULL", [])
            .unwrap();
        let dups = backfill_peer_ids(&store.conn()).unwrap();
        assert_eq!(dups, vec![("dup-a2".to_string(), peer_a.to_string())]);

        // Registry::insert_peer refuses both peer_a and peer_b with DUPLICATE_PEER.
        match r.insert_peer("another-a", &PeerAddr::new(peer_a)) {
            Err(ComputerError::BadRequest(m)) => assert_eq!(m, DUPLICATE_PEER),
            other => panic!("{other:?}"),
        }
        match r.insert_peer("another-b", &PeerAddr::new(peer_b)) {
            Err(ComputerError::BadRequest(m)) => assert_eq!(m, DUPLICATE_PEER),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn fr_x9h_the_url_migration_deletes_url_only_computers_and_what_names_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ember.db");
        let before = crate::store::migration_position(schema::URL_DROP_MIGRATION).unwrap();
        let peer = ember_network::transport::SecretKey::generate().peer_id();
        {
            let mut conn = rusqlite::Connection::open(&path).unwrap();
            crate::store::migrate_up_to(&mut conn, before).unwrap();
            conn.execute(
                "INSERT INTO computers (id, name, url, token, created_at, peer_json, peer_id)
                 VALUES ('by-url', 'by-url', 'http://10.0.0.2:8741', 't', 1, NULL, NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO computers (id, name, url, token, created_at, peer_json, peer_id)
                 VALUES ('by-peer', 'by-peer', '', 't', 2, ?1, ?2)",
                params![format!(r#"{{"peer":"{peer}"}}"#), peer.to_string()],
            )
            .unwrap();
            for id in ["by-url", "by-peer"] {
                conn.execute(
                    "INSERT INTO session_computer (session_id, computer_id, switched_at) VALUES (?1, ?1, 0)",
                    params![id],
                )
                .unwrap();
                conn.execute("INSERT INTO session_designated (session_id, computer_id) VALUES (?1, ?1)", params![id])
                    .unwrap();
                conn.execute(
                    "INSERT INTO browser_egress (project, kind, value, updated_at) VALUES (?1, 'computer', ?1, 0)",
                    params![id],
                )
                .unwrap();
            }
        }
        let store = Arc::new(Store::open(&path).unwrap());
        let r = Registry::new(store.clone());
        let ids: Vec<String> = r.list().unwrap().into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["by-peer"]);
        assert!(r.session_computer("by-url").unwrap().is_none());
        assert!(r.designated("by-url").unwrap().is_none());
        assert_eq!(r.session_computer("by-peer").unwrap().unwrap().computer_id, "by-peer");
        assert_eq!(r.designated("by-peer").unwrap().as_deref(), Some("by-peer"));
        let egress: Vec<String> = {
            let conn = store.conn();
            let mut st = conn.prepare("SELECT project FROM browser_egress ORDER BY project").unwrap();
            let rows = st.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
            rows
        };
        assert_eq!(egress, ["by-peer"]);
        // The column is gone.
        let has_url: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM pragma_table_info('computers') WHERE name = 'url'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(has_url, 0);
    }

    #[test]
    fn fr_x9h_the_token_migration_drops_the_column_and_keeps_the_computers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ember.db");
        let before = crate::store::migration_position(schema::TOKEN_DROP_MIGRATION).unwrap();
        let peer = ember_network::transport::SecretKey::generate().peer_id();
        {
            let mut conn = rusqlite::Connection::open(&path).unwrap();
            crate::store::migrate_up_to(&mut conn, before).unwrap();
            conn.execute(
                "INSERT INTO computers (id, name, token, created_at, peer_json, peer_id) VALUES ('pi', 'pi', 'old-node-token', 1, ?1, ?2)",
                params![format!(r#"{{"peer":"{peer}"}}"#), peer.to_string()],
            )
            .unwrap();
        }
        let store = Arc::new(Store::open(&path).unwrap());
        let r = Registry::new(store.clone());
        let list = r.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].peer.as_ref().unwrap().peer, peer);
        let has_token: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM pragma_table_info('computers') WHERE name = 'token'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(has_token, 0);
    }

    #[test]
    fn session_computer_replaces_and_notice_is_taken_once() {
        let r = Registry::open_in_memory().unwrap();
        let c = r.insert_peer("pi", &PeerAddr::new(ember_network::transport::SecretKey::generate().peer_id())).unwrap();
        assert!(r.session_computer("s1").unwrap().is_none());
        r.set_session_computer("s1", &c.id, Some(&sample_env()), Some("moved")).unwrap();
        let sc = r.session_computer("s1").unwrap().unwrap();
        assert_eq!(sc.computer_id, c.id);
        assert_eq!(sc.env.unwrap().hostname, "pi");
        assert!(matches!(r.remove(&c.id), Err(ComputerError::InUse(_, 1))));
        assert_eq!(r.take_notice("s1").unwrap().as_deref(), Some("moved"));
        assert_eq!(r.take_notice("s1").unwrap(), None);
        r.set_session_computer("s1", LOCAL, None, None).unwrap();
        let sc = r.session_computer("s1").unwrap().unwrap();
        assert_eq!(sc.computer_id, LOCAL);
        assert!(sc.env.is_none());
        assert!(r.remove(&c.id).unwrap());
    }

    #[test]
    fn env_description_names_the_computer_and_its_tools() {
        let d = env_description("pi", &sample_env());
        assert!(d.contains("\"pi\" (hostname pi)"), "{d}");
        assert!(d.contains("Debian GNU/Linux 13, aarch64 (kernel 6.12.0)"), "{d}");
        assert!(d.contains("user pi, home /home/pi, login shell /bin/bash"), "{d}");
        assert!(d.contains("cargo (cargo 1.90.0)"), "{d}");
        assert!(d.contains("replaces any earlier description"), "{d}");
    }

    fn record(id: &str, agent: AgentKind, cwd: &std::path::Path) -> SessionRecord {
        SessionRecord {
            id: id.into(),
            project: "acme".into(),
            agent,
            agent_unknown: false,
            cwd: cwd.to_string_lossy().into_owned(),
            model: None,
            native_id: None,
            status: SessionStatus::Idle,
            title: "t".into(),
            created_at: 0,
            updated_at: 0,
            last_seq: 0,
            account_id: None,
            account_reason: None,
            pinned: false,
            archived: false,
            chat_mode: crate::store::ChatMode::Agent,
            resumed: false,
        }
    }

    /// FR-X8, D63: where the mounter places the project (ProjFS on a Windows server), the start
    /// is told that directory, for Claude Code and ACP sessions alike.
    #[tokio::test]
    async fn prepare_start_returns_the_directory_the_mounter_placed() {
        let f = mount::tests::fx_with(false, true);
        let proj = f.base.join("proj");
        let net = ember_network::transport::mem::MemNetwork::new();
        let st = crate::transport::ServerTransport::new(net.transport());
        let c = Computers::with_transport(
            Registry::open_in_memory().unwrap(),
            default_connector(),
            Some("/x/ember-exec".into()),
            Some(st.dialer.clone()),
        );
        let sockets = ember_platform::test_support::ScratchSocketDir::new();
        c.set_runtime_dir(sockets.path().to_path_buf());
        c.enable_mounts(f.mounts.clone(), Some(sockets.path())).unwrap();
        let node = PeerAddr::new(ember_network::transport::SecretKey::generate().peer_id());
        let pi = c.register("pi", &node).unwrap();
        for s in ["claude", "acp"] {
            c.registry().set_session_computer(s, &pi.id, Some(&sample_env()), None).unwrap();
        }
        let placed = f.base.join("mounts").join("proj");
        let claude_rec = record("claude", AgentKind::ClaudeCode, &proj);
        let claude = c.prepare_start(&claude_rec).await.unwrap();
        assert_eq!(claude, Some(placed.clone()));
        // The shim learns the placed root and the node's root, to send the node's path (FR-X8).
        let mut req = StartRequest { cwd: placed.clone(), ..Default::default() };
        c.configure_start(&claude_rec, &mut req).unwrap();
        let roots = req.env.iter().find(|(k, _)| k == shim::ENV_MOUNT_ROOTS).map(|(_, v)| v.clone());
        assert_eq!(roots, Some(format!("{}\t{}", placed.display(), proj.display())));
        // A second session on the same project shares the mount and gets the same directory.
        let acp_kind = AgentKind::Acp(crate::agents::AcpName::register("acp-x8-placed").unwrap());
        let acp = c.prepare_start(&record("acp", acp_kind, &proj)).await.unwrap();
        assert_eq!(acp, Some(placed));
        c.shutdown().await;
    }

    #[tokio::test]
    async fn claude_sessions_on_a_node_get_their_cwd_mounted() {
        let f = mount::tests::fx(false);
        let proj = f.base.join("proj");
        // FR-X9h: the node is reached over the transport (here the in-memory one).
        let net = ember_network::transport::mem::MemNetwork::new();
        let st = crate::transport::ServerTransport::new(net.transport());
        let c = Computers::with_transport(
            Registry::open_in_memory().unwrap(),
            default_connector(),
            Some("/x/ember-exec".into()),
            Some(st.dialer.clone()),
        );
        let sockets = ember_platform::test_support::ScratchSocketDir::new();
        c.set_runtime_dir(sockets.path().to_path_buf());
        c.enable_mounts(f.mounts.clone(), Some(sockets.path())).unwrap();
        let node = PeerAddr::new(ember_network::transport::SecretKey::generate().peer_id());
        let pi = c.register("pi", &node).unwrap();
        for s in ["claude", "codex"] {
            c.registry().set_session_computer(s, &pi.id, Some(&sample_env()), None).unwrap();
        }

        // Codex needs no mount (its tools run on the node as work through its executor, FR-X9l).
        c.prepare_start(&record("codex", AgentKind::Codex, &proj)).await.unwrap();
        assert!(f.mounted.lock().unwrap().is_empty());

        let claude = record("claude", AgentKind::ClaudeCode, &proj);
        c.prepare_start(&claude).await.unwrap();
        assert_eq!(*f.mounted.lock().unwrap(), std::slice::from_ref(&proj));
        let mut req = StartRequest { cwd: proj.clone(), ..Default::default() };
        c.configure_start(&claude, &mut req).unwrap();
        let ctl = req.env.iter().find(|(k, _)| k == mount::ENV_CTL).map(|(_, v)| v.clone()).unwrap();
        #[cfg(unix)]
        {
            let ctl = std::path::Path::new(&ctl);
            assert_eq!(ctl.parent(), Some(sockets.path().join(mount::AGENT_SOCKETS).as_path()), "{}", ctl.display());
            assert!(ctl.file_name().unwrap().to_str().unwrap().starts_with("mount-"), "{}", ctl.display());
        }

        // Back on this server: the mount is released.
        c.registry().set_session_computer("claude", LOCAL, None, None).unwrap();
        c.prepare_start(&claude).await.unwrap();
        assert!(f.mounted.lock().unwrap().is_empty());
        assert_eq!(f.unmounts.load(std::sync::atomic::Ordering::SeqCst), 1);

        // A missing project on the node fails the start with a clear error.
        c.registry().set_session_computer("claude", &pi.id, Some(&sample_env()), None).unwrap();
        let e = c.prepare_start(&record("claude", AgentKind::ClaudeCode, &f.base.join("gone"))).await.unwrap_err();
        assert!(e.to_string().contains("does not exist on computer"), "{e:#}");
        c.shutdown().await;
    }

    #[tokio::test]
    async fn fr_x1_without_a_mount_claude_code_on_a_node_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        // The same path exists on this server: without the refusal the agent would edit it here.
        let proj = dir.path().join("proj");
        std::fs::create_dir(&proj).unwrap();
        let dialer = Dialer::new(ember_network::transport::mem::MemNetwork::new().transport());
        let c = Computers::with_transport(Registry::open_in_memory().unwrap(), default_connector(), Some("/x/ember-exec".into()), Some(dialer));
        assert!(c.mounts().is_none());
        let pi = c.register("pi", &PeerAddr::new(ember_network::transport::SecretKey::generate().peer_id())).unwrap();
        let acp = AgentKind::Acp(crate::agents::AcpName::register("fr-x1-acp").unwrap());
        for (id, agent) in [("claude", AgentKind::ClaudeCode), ("acp", acp)] {
            c.registry().set_session_computer(id, &pi.id, Some(&sample_env()), None).unwrap();
            let e = c.prepare_start(&record(id, agent, &proj)).await.unwrap_err();
            let msg = format!("{e:#}");
            assert!(msg.contains("\"pi\"") && msg.contains("project mount"), "{msg}");
            assert!(
                matches!(e.downcast_ref::<mount::MountError>(), Some(mount::MountError::Unavailable { .. })),
                "{msg}"
            );
        }

        // Codex runs its tools on the node through the exec-server: no mount needed.
        c.registry().set_session_computer("codex", &pi.id, Some(&sample_env()), None).unwrap();
        c.prepare_start(&record("codex", AgentKind::Codex, &proj)).await.unwrap();
        // On the main server itself Claude Code needs no mount.
        c.prepare_start(&record("never-switched", AgentKind::ClaudeCode, &proj)).await.unwrap();
        c.registry().set_session_computer("claude", LOCAL, None, None).unwrap();
        c.prepare_start(&record("claude", AgentKind::ClaudeCode, &proj)).await.unwrap();
    }

    #[test]
    fn notice_names_both_computers_and_asks_to_reread() {
        let n = switch_notice("mac", "pi");
        assert!(n.contains("now working on \"pi\" (moved from \"mac\")"));
        assert!(!n.contains("invalid"));
        assert!(n.contains("re-read any file before editing it"));
    }
}
