//! The value types the platform functions take and return.
//!
//! They are part of ember-node's wire (JSON, byte payloads as base64 strings): ember-node's
//! `proto` types embed them and every caller names them by their `ember_platform::types` path.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Serde helper: `Vec<u8>` as a standard base64 string.
pub mod b64 {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        STANDARD.decode(s).map_err(serde::de::Error::custom)
    }
}

// ---------------------------------------------------------------------------------------------
// Environment (FR-X3)

/// Description of the computer, for the agent's replaceable environment block (FR-X3, FR-S7).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvInfo {
    /// `std::env::consts::OS`: `macos`, `linux`, …
    pub os: String,
    /// Human-readable OS release, e.g. `macOS 26.5` or the `PRETTY_NAME` of `/etc/os-release`.
    pub os_version: Option<String>,
    /// Kernel release (`uname -r`).
    pub kernel: Option<String>,
    /// `std::env::consts::ARCH`: `aarch64`, `x86_64`, …
    pub arch: String,
    pub hostname: String,
    pub user: Option<String>,
    pub home: Option<PathBuf>,
    /// The user's login shell (`$SHELL`).
    pub shell: Option<String>,
    /// The roots file and exec operations are confined to.
    pub roots: Vec<PathBuf>,
    /// Toolchains found on the daemon's `PATH`, keyed by tool name.
    pub toolchains: BTreeMap<String, Toolchain>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Toolchain {
    pub path: PathBuf,
    /// First non-empty line of `<tool> --version` (or the tool's equivalent).
    pub version: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Listening ports (FR-P7)

/// How far a listening socket is reachable, from its local address.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PortScope {
    /// 127.0.0.0/8 or ::1.
    Loopback,
    /// Any other concrete address.
    Lan,
    /// 0.0.0.0 or ::.
    Any,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PortOwnerKind {
    Term,
    Job,
}

/// The terminal or job a listening process descends from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortOwner {
    pub kind: PortOwnerKind,
    pub id: String,
}

/// One TCP port in LISTEN state. Carries no command line, environment, cwd or user name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListeningPort {
    pub port: u16,
    pub scope: PortScope,
    /// Executable name only.
    pub process: String,
    pub owner: PortOwner,
    /// The address the socket is bound to, when it is one specific address (scope `loopback`
    /// or `lan`): such a port answers on that address only (FR-L18, #519). Absent for scope
    /// `any` and from older nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Commands (FR-X1)

/// What to run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Program {
    /// Run this argv directly (no shell).
    Argv(Vec<String>),
    /// Run through `/bin/sh -c`. Use `Argv(["zsh", "-lc", …])` for another shell.
    Shell(String),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CommandSpec {
    pub program: Program,
    /// Working directory; must be inside an allowed root.
    pub cwd: PathBuf,
    /// Variables added to (or overriding) the daemon's environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Start from an empty environment instead of the daemon's.
    #[serde(default)]
    pub env_clear: bool,
}

impl std::fmt::Debug for CommandSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandSpec")
            .field("program", &self.program)
            .field("cwd", &self.cwd)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("env_clear", &self.env_clear)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct PtySize {
    pub rows: u16,
    pub cols: u16,
}

/// What a running command reports: its start, output, and exit or error last (the node's exec,
/// carried as `ExecEvent` on the work wire).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum ExecEvent {
    Started {
        pid: u32,
    },
    Stdout {
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    Stderr {
        #[serde(with = "b64")]
        data: Vec<u8>,
    },
    /// Last message. Exactly one of `code` and `signal` is set.
    Exit {
        code: Option<i32>,
        signal: Option<i32>,
    },
    /// The command could not be started or the session failed; last message.
    Error {
        message: String,
    },
}
