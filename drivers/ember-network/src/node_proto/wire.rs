//! Wire types shared by the node daemon (ember-node's `api`) and its client (`node_proto::client`,
//! feature `node-client`).
//!
//! Every request and response is JSON. Byte payloads (file contents, process output, stdin) are
//! base64 strings so that one encoding carries over any transport. The node ↔ server transport
//! is not decided yet (`INTENT.md` Q7).

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------------------------
// Errors

/// Body of every non-2xx response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub error: String,
    /// Set on [`ErrorCode::PreconditionFailed`]: the file's current hash, `None` if it is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_sha256: Option<String>,
    /// For a failed file operation: the portable name of the OS error (`ENOENT`, `ENOTEMPTY`,
    /// `EEXIST`, …), so a client on another OS can map it to its own errno (numbers differ
    /// between macOS and Linux). Policy refusals are `EACCES`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errno: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Unauthorized,
    /// The path resolves outside every allowed root.
    ForbiddenPath,
    NotFound,
    PreconditionFailed,
    BadRequest,
    Internal,
    /// The operation conflicts with current state, for example a terminal create at its limit.
    Conflict,
    Timeout,
    /// The receiver's output or request limit was exceeded (413).
    TooLarge,
    /// The file receiver (FR-F16): not enough free space for an offer (507).
    NoSpace,
    /// The file receiver: the offer expired before an answer (410).
    Expired,
    /// The file receiver: the receive mode refuses the offer (403).
    Forbidden,
    /// The editor launch (FR-W4b, D55): no DarkPyonix manager is known on this computer (503).
    ManagerNotInstalled,
    /// The editor launch: the manager has no editor server of that runtime installed (503).
    OseNotInstalled,
    /// The editor launch: the manager did not answer (502).
    ManagerUnreachable,
    /// The editor launch: the manager refused for another reason (502).
    ManagerError,
    /// `/exec-server` (FR-X5, #1047): no codex binary on this computer, neither
    /// `EMBER_NODE_CODEX_BIN` nor `codex` on `PATH` (503).
    CodexNotInstalled,
}

// ---------------------------------------------------------------------------------------------
// Health and environment

/// The node's health answer. Besides `ok` and the version it announces what the computer is
/// and which kinds of agent work it takes (SPEC FR-X10a): the server copies these into every
/// probed computer status. A field the node does not send stays empty, never guessed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Health {
    pub ok: bool,
    pub version: String,
    /// `std::env::consts::OS`: `macos`, `linux`, `windows`, ...
    #[serde(default)]
    pub os: Option<String>,
    /// The OS name (`macOS`, the `NAME` of `/etc/os-release`), as the metrics sample reads it.
    #[serde(default)]
    pub os_name: Option<String>,
    /// The OS version (`15.2`, `VERSION_ID`).
    #[serde(default)]
    pub os_version: Option<String>,
    /// `std::env::consts::ARCH`: `aarch64`, `x86_64`, ...
    #[serde(default)]
    pub arch: Option<String>,
    /// The kinds of agent work this node takes (FR-X10).
    #[serde(default)]
    pub kinds: Vec<NodeKind>,
}

/// The kinds of agent work a node takes (SPEC FR-X10). The work wire's `Describe` (FR-X9a)
/// names the same four.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    /// Files, terminals and commands on a computer.
    CommonAgent,
    /// The desktop: screen, pointer and keyboard.
    ComputerUse,
    /// A phone.
    MobileUse,
    /// A browser.
    BrowserUse,
}

// ---------------------------------------------------------------------------------------------
// Computer metrics (FR-X7)

/// One sample of the computer's status, for the monitor sheet (FR-L21). A value the OS does not
/// expose is `None` or an empty list, never an estimate. Network counters are cumulative since
/// boot: the client derives rates from two samples.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MetricsSample {
    /// Wall clock of the sample, milliseconds since the Unix epoch.
    pub at_ms: u64,
    pub cpu: CpuMetrics,
    pub memory: Option<MemoryMetrics>,
    pub disks: Vec<DiskMetrics>,
    pub network: Vec<NetMetrics>,
    /// Sensors the OS exposes; empty when none (many macOS and VM hosts).
    pub temperatures: Vec<TempMetrics>,
    pub gpu: GpuReport,
    /// The top processes, busiest first (CPU, then memory).
    pub processes: Vec<ProcessMetrics>,
    /// How many processes the computer runs in all (the list above is cut to the top).
    pub process_count: u32,
    /// The processor's name as the OS reports it (`Apple M2 Pro`); `None` when it says nothing.
    /// Absent from an older node (#389).
    #[serde(default)]
    pub chip: Option<String>,
    /// The OS name (`macOS`, the `NAME` of `/etc/os-release`); `None` where the node cannot read it.
    #[serde(default)]
    pub os_name: Option<String>,
    /// The OS version (`15.2`, `VERSION_ID`); `None` where the node cannot read it.
    #[serde(default)]
    pub os_version: Option<String>,
    /// Why [`ProcessMetrics::power_watts`] is empty, when it is.
    #[serde(default)]
    pub power_reason: Option<String>,
    /// The agent processes of Ember sessions among this computer's processes. The node leaves it
    /// empty; the server fills it for the computer its agents run on (FR-X7, #389).
    #[serde(default)]
    pub sessions: Vec<SessionProcess>,
    /// Fans the OS lets the node read, in RPM (FR-X7c); empty where it cannot.
    #[serde(default)]
    pub fans: Vec<FanMetrics>,
    /// Why `fans` is empty, when it is.
    #[serde(default)]
    pub fan_reason: Option<String>,
}

/// One fan and its speed (FR-X7c).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FanMetrics {
    pub label: String,
    pub rpm: u32,
}

/// One agent process of an Ember session (FR-X7): the client marks the process row with that
/// pid as the member's.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionProcess {
    pub pid: u32,
    pub session: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CpuMetrics {
    /// Mean over all cores, 0 to 100.
    pub total_percent: Option<f32>,
    /// Per logical core, 0 to 100.
    pub cores: Vec<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryMetrics {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiskMetrics {
    pub name: String,
    pub mount: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetMetrics {
    pub interface: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TempMetrics {
    pub label: String,
    pub celsius: f32,
}

/// GPU status. `devices` is empty with a `reason` when the node has no verified way to read it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GpuReport {
    pub devices: Vec<GpuMetrics>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GpuMetrics {
    pub name: String,
    pub utilization_percent: Option<f32>,
    pub memory_total_bytes: Option<u64>,
    pub memory_used_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProcessMetrics {
    pub pid: u32,
    pub name: String,
    /// Percent of one core (a busy multi-thread process can exceed 100).
    pub cpu_percent: f32,
    /// Resident memory.
    pub memory_bytes: u64,
    /// Power drawn by the process, in watts, where the OS gives it; `None` otherwise (see
    /// [`MetricsSample::power_reason`]). Absent from an older node (#389).
    #[serde(default)]
    pub power_watts: Option<f32>,
}

/// `GET /metrics?top=<n>`: how many processes to list (default 20, at most 200).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetricsQuery {
    pub top: Option<usize>,
}
