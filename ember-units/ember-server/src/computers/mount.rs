//! Project mount: Claude Code's file tools on the session's current computer (#6, FR-X2).
//!
//! Claude Code's Read, Edit, Write, Glob and Grep run inside the `claude` process on **this
//! server** (Grep through its embedded ripgrep). For a session on another computer, the node's
//! project directory is mounted here **at the same absolute path**, so the paths the agent sees
//! are the node's and every file syscall goes to the node's file API (`docs/design/
//! INTERCEPTION.md`, option (a); `docs/design/COMPUTERS.md` § Project mount). Bash already runs
//! on the node through `ember-exec` ([`super::shim`]).
//!
//! | Server OS | Mechanism (feature) | Privileges |
//! |-|-|-|
//! | macOS (Mac mini) | loopback NFSv3 server in this process ([`nfs`], `nfsserve`) + `/sbin/mount_nfs` (`mount-nfs`) | none for a mount point this user owns **[U]**; creating a missing mount point outside the user's directories needs a one-time `sudo` (and `/etc/auto_master` for `/home`, `/etc/synthetic.conf` for a new top-level directory) |
//! | Linux (Raspberry Pi) | FUSE in this process ([`served`] over `ember_platform::fuse`, `fuser`) via setuid `fusermount3` (`mount-fuse`) | none for an owned mount point (package `fuse3`); creating `/Users/<u>/…` or `/home/<other>/…` needs a one-time `sudo mkdir`+`chown` |
//! | Windows | a ProjFS projection of this process ([`served`] over `ember_platform::projfs`) in a new directory under [`ENV_MOUNT_DIR`] (`mount-projfs`) | none; the Windows feature `Client-ProjFS` is turned on once by an administrator |
//!
//! On Windows a node's path (`/Users/a/proj`) is not a path there, so the mount is not at the
//! node's path: [`Mounter::place`] picks a new directory and [`ProjectMounts::acquire`] returns
//! it (SPEC `FR-X8`): the server CLI's working directory, and the cwd of a Claude Code or ACP
//! session's agent ([`super::Computers::prepare_start`] hands it to the start request).
//!
//! The release build turns on `mount-nfs` for macOS and `mount-fuse` for Linux
//! (`.github/workflows/publish-release.yml`). Without a mechanism (a build without any of these
//! features, or `EMBER_MOUNT=off`), nothing is mounted and a Claude Code or ACP session on another
//! computer is **refused** at start ([`MountError::Unavailable`], `Computers::prepare_start`): its
//! file tools would otherwise act on this server's disk instead of the node's (FR-X1, FR-X2).
//! Sessions on this server need no mount and are unaffected.
//!
//! # Lifecycle
//!
//! - **Mount** before a Claude Code session's agent starts on a node (a [`crate::session::Sessions`] prepare hook,
//!   `Computers::install`): the session's cwd is mounted, or an existing mount covering it (same
//!   computer) is shared. Failure fails the start with a clear message.
//! - **Unmount** when no session needs it: on a switch away ([`ProjectMounts::release`]), when a
//!   periodic sweep finds none of its sessions live (idle release, exit, deletion), and at
//!   shutdown. The mount point directories this module created are removed again.
//! - **Freshness**: the `ember-exec` shim sends `invalidate` on a private datagram socket
//!   ([`CtlSocket`], `EMBER_MOUNT_CTL`) after every remote command, so what Bash changed on the
//!   node is seen by the next Read; other changes on the node show within the attribute TTL (1 s).
//!
//! # Failure behaviour
//!
//! Every node call has a deadline ([`remote_fs::CacheConfig::op_timeout`], 4 s) shorter than the
//! NFS client's per-try timeout (5 s), and NFS mounts are `soft` with `deadtimeout`, so a lost
//! node turns into `EIO`/`ETIMEDOUT` from the syscall, never an unkillable process. The outage is
//! also put in front of the agent's next message as a system notice
//! ([`ProjectMounts::outage_notice`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use ember_network::transport::Dialer;

use super::node_path::{NodePath, NodePathError};
use super::Computer;

pub mod cmd;
#[cfg(feature = "mount-nfs")]
pub mod nfs;
pub mod remote_fs;
pub mod served;

use cmd::{MountPoint, Os};
use remote_fs::{CacheConfig, FileKind, FsErr, NodeFs, RemoteFs, WorkFs, ROOT_ID};

/// Whether this build mounts with FUSE: the `mount-fuse` feature on an OS where the platform
/// driver has FUSE (Linux).
#[cfg(feature = "mount-fuse")]
const FUSE: bool = ember_platform::fuse::AVAILABLE;
#[cfg(not(feature = "mount-fuse"))]
const FUSE: bool = false;

/// `off`, `nfs`, `fuse`, `projfs` or `auto` (default): which mechanism mounts project directories.
pub const ENV_MOUNT: &str = "EMBER_MOUNT";
/// Where a mechanism that does not mount at the node's path (ProjFS on Windows) makes its mount
/// directories; this server owns it and clears what an earlier run left there. Default
/// `<temp>/ember-mounts`.
pub const ENV_MOUNT_DIR: &str = "EMBER_MOUNT_DIR";
/// `1` allows mounting over a non-empty directory of the same path on this server.
pub const ENV_SHADOW: &str = "EMBER_MOUNT_SHADOW";
/// Attribute / listing cache lifetime in milliseconds (default 1000).
pub const ENV_TTL_MS: &str = "EMBER_MOUNT_TTL_MS";
/// Path of the control socket, given to the `ember-exec` shim.
pub const ENV_CTL: &str = "EMBER_MOUNT_CTL";
/// The user name prefix of a mount held by a server CLI call (SPEC `FR-X8`). Such a user holds
/// the mount until the call releases it, so the idle sweep counts it as live.
pub const CALL_USER_PREFIX: &str = "server-cli:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mechanism {
    Off,
    Nfs,
    Fuse,
    Projfs,
}

/// Whether this build projects with ProjFS and runs where ProjFS exists (Windows).
#[cfg(feature = "mount-projfs")]
const PROJFS: bool = ember_platform::projfs::AVAILABLE;
#[cfg(not(feature = "mount-projfs"))]
const PROJFS: bool = false;

#[derive(Debug, Clone)]
pub struct MountSettings {
    pub mechanism: Mechanism,
    pub cache: CacheConfig,
    /// Mount over a non-empty directory (hiding it while mounted).
    pub allow_shadow: bool,
    /// How long a mount with no live session is kept before unmounting.
    pub idle_grace: Duration,
    /// Where a mechanism that picks its own mount directory makes them ([`ENV_MOUNT_DIR`]).
    pub mount_dir: PathBuf,
}

impl MountSettings {
    /// What this build and platform support, overridden by [`ENV_MOUNT`].
    pub fn from_env() -> MountSettings {
        Self::from_vars(|k| std::env::var(k).ok())
    }

    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> MountSettings {
        let auto = compiled_mechanism();
        let mechanism = match get(ENV_MOUNT).as_deref() {
            Some("off" | "0" | "false") => Mechanism::Off,
            Some("nfs") => Mechanism::Nfs,
            Some("fuse") => Mechanism::Fuse,
            Some("projfs") => Mechanism::Projfs,
            _ => auto,
        };
        let mut cache = CacheConfig { op_timeout: Duration::from_secs(4), ..CacheConfig::default() };
        if let Some(ms) = get(ENV_TTL_MS).and_then(|v| v.parse().ok()) {
            cache.attr_ttl = Duration::from_millis(ms);
        }
        MountSettings {
            mechanism,
            cache,
            allow_shadow: get(ENV_SHADOW).as_deref() == Some("1"),
            idle_grace: Duration::from_secs(120),
            mount_dir: get(ENV_MOUNT_DIR).map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("ember-mounts")),
        }
    }
}

/// The mechanism `auto` picks for this build and platform: FUSE on Linux (no root needed),
/// ProjFS on Windows, else NFS, else none.
pub fn compiled_mechanism() -> Mechanism {
    if FUSE {
        Mechanism::Fuse
    } else if PROJFS {
        Mechanism::Projfs
    } else if cfg!(feature = "mount-nfs") {
        Mechanism::Nfs
    } else {
        Mechanism::Off
    }
}

// ---------------------------------------------------------------------------------------------
// Mechanisms

/// A live kernel mount.
#[async_trait]
pub trait ActiveMount: Send + Sync {
    async fn unmount(self: Box<Self>) -> anyhow::Result<()>;
}

/// Puts a [`RemoteFs`] into the kernel at a path.
#[async_trait]
pub trait Mounter: Send + Sync {
    fn name(&self) -> &'static str;
    /// Where the node's `root` on `computer` is mounted here: `None` for the same path (NFS,
    /// FUSE), or a directory this mounter creates in [`Mounter::mount`] and removes on unmount
    /// (ProjFS on Windows, where a node's path is not a local path). The same computer and
    /// path give the same directory, so a tool that keys its state on the cwd finds it again.
    fn place(&self, _computer: &str, _root: &Path) -> Option<PathBuf> {
        None
    }
    /// Mount `fs` at `at`, an existing directory owned by this user.
    async fn mount(&self, fs: Arc<RemoteFs>, at: &Path) -> anyhow::Result<Box<dyn ActiveMount>>;
    /// Remove whatever is mounted at `at` (a stale mount left by an earlier run).
    async fn force_unmount(&self, at: &Path) -> anyhow::Result<()>;
}

/// No mechanism: every mount attempt fails with an explanation.
pub struct NoMount;

#[async_trait]
impl Mounter for NoMount {
    fn name(&self) -> &'static str {
        "none"
    }

    async fn mount(&self, _fs: Arc<RemoteFs>, at: &Path) -> anyhow::Result<Box<dyn ActiveMount>> {
        anyhow::bail!(
            "cannot mount {}: this ember server was built without a project mount (features \
             mount-nfs on macOS, mount-fuse on Linux, mount-projfs on Windows)",
            at.display()
        )
    }

    async fn force_unmount(&self, _at: &Path) -> anyhow::Result<()> {
        Ok(())
    }
}

/// How long a mount or unmount command may run.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);

/// Run a mount/unmount command with a deadline; the error carries its stderr.
pub async fn run_cmd(c: &cmd::Cmd) -> anyhow::Result<()> {
    let out = tokio::time::timeout(COMMAND_TIMEOUT, c.to_tokio().output())
        .await
        .map_err(|_| anyhow::anyhow!("{} timed out", c.program.display()))??;
    if out.status.success() {
        Ok(())
    } else {
        anyhow::bail!(
            "{} {} failed ({}): {}",
            c.program.display(),
            c.args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )
    }
}

/// Unmount gently, then by force. Only the NFS and FUSE mounters call it.
#[cfg_attr(not(any(feature = "mount-nfs", feature = "mount-fuse")), allow(dead_code))]
async fn unmount_at(os: Os, fuse: bool, at: &Path) -> anyhow::Result<()> {
    match run_cmd(&cmd::unmount(os, fuse, at, false)).await {
        Ok(()) => Ok(()),
        Err(e) => {
            tracing::warn!(path = %at.display(), "unmount failed ({e:#}); forcing");
            run_cmd(&cmd::unmount(os, fuse, at, true)).await
        }
    }
}

/// Loopback NFS server + the OS NFS client.
#[cfg(feature = "mount-nfs")]
pub struct NfsMounter {
    pub os: Os,
}

#[cfg(feature = "mount-nfs")]
struct NfsActive {
    os: Os,
    at: PathBuf,
    server: nfs::NfsServer,
}

#[cfg(feature = "mount-nfs")]
#[async_trait]
impl ActiveMount for NfsActive {
    async fn unmount(self: Box<Self>) -> anyhow::Result<()> {
        let res = unmount_at(self.os, false, &self.at).await;
        // Stop serving only after the kernel let go (or gave up).
        self.server.stop();
        res
    }
}

#[cfg(feature = "mount-nfs")]
#[async_trait]
impl Mounter for NfsMounter {
    fn name(&self) -> &'static str {
        "nfs"
    }

    async fn mount(&self, fs: Arc<RemoteFs>, at: &Path) -> anyhow::Result<Box<dyn ActiveMount>> {
        let server = nfs::NfsServer::start(fs).await?;
        let c = cmd::nfs_mount(self.os, &cmd::NfsOptions::new(server.port), at);
        if let Err(e) = run_cmd(&c).await {
            server.stop();
            return Err(e);
        }
        Ok(Box::new(NfsActive { os: self.os, at: at.to_path_buf(), server }))
    }

    async fn force_unmount(&self, at: &Path) -> anyhow::Result<()> {
        run_cmd(&cmd::unmount(self.os, false, at, true)).await
    }
}

/// In-process FUSE (Linux; the driver answers `Unsupported` elsewhere).
#[cfg(feature = "mount-fuse")]
pub struct FuseMounter {
    pub ttl: Duration,
}

#[cfg(feature = "mount-fuse")]
struct FuseActive(ember_platform::fuse::Mount);

#[cfg(feature = "mount-fuse")]
#[async_trait]
impl ActiveMount for FuseActive {
    async fn unmount(self: Box<Self>) -> anyhow::Result<()> {
        let m = self.0;
        tokio::task::spawn_blocking(move || m.unmount()).await??;
        Ok(())
    }
}

#[cfg(feature = "mount-fuse")]
#[async_trait]
impl Mounter for FuseMounter {
    fn name(&self) -> &'static str {
        "fuse"
    }

    async fn mount(&self, fs: Arc<RemoteFs>, at: &Path) -> anyhow::Result<Box<dyn ActiveMount>> {
        let (rt, ttl, at) = (tokio::runtime::Handle::current(), self.ttl, at.to_path_buf());
        // `RemoteFs` is the served filesystem (`served`), which the driver mounts through FUSE.
        let m = tokio::task::spawn_blocking(move || ember_platform::fuse::mount(fs, &at, ttl, rt)).await??;
        Ok(Box::new(FuseActive(m)))
    }

    async fn force_unmount(&self, at: &Path) -> anyhow::Result<()> {
        run_cmd(&cmd::unmount(Os::Linux, true, at, true)).await
    }
}

/// A ProjFS projection in a new directory under [`MountSettings::mount_dir`] (Windows).
#[cfg(feature = "mount-projfs")]
pub struct ProjfsMounter {
    dir: PathBuf,
    /// Whether the roots an earlier run left were cleared (at the first mount).
    swept: std::sync::atomic::AtomicBool,
}

#[cfg(feature = "mount-projfs")]
impl ProjfsMounter {
    pub fn new(dir: PathBuf) -> ProjfsMounter {
        ProjfsMounter { dir, swept: std::sync::atomic::AtomicBool::new(false) }
    }

    /// Clear the roots an earlier run of this server left (it stopped while projecting), without
    /// anything reaching a computer.
    async fn sweep(&self) {
        if self.swept.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let (dir, rt) = (self.dir.clone(), tokio::runtime::Handle::current());
        let _ = tokio::task::spawn_blocking(move || {
            let Ok(slots) = std::fs::read_dir(&dir) else { return };
            for slot in slots.flatten().map(|e| e.path()) {
                for root in std::fs::read_dir(&slot).into_iter().flatten().flatten().map(|e| e.path()) {
                    if let Err(e) = ember_platform::projfs::discard(&root, rt.clone()) {
                        tracing::warn!(path = %root.display(), "project mount: a root left by an earlier run stays: {e}");
                    }
                }
                let _ = std::fs::remove_dir(&slot);
            }
        })
        .await;
    }
}

/// The directory for the node's `root` on `computer` under `dir`: `<dir>/<short hash>/<leaf>`.
/// The hash is of the computer's id and the path by the node's rules (a Windows node's path
/// without case), so one project is one directory across mounts and a tool keyed on the cwd
/// (Claude Code's session store) resumes. The project's own name is last, so tools that show the
/// folder name show the project's.
#[cfg(feature = "mount-projfs")]
fn stable_dir(dir: &Path, computer: &str, root: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    let (key, leaf) = match node_path(root) {
        Ok(p) => {
            let windows = p.kind() != super::node_path::Kind::Unix;
            let names: Vec<String> =
                p.names().iter().map(|n| if windows { n.to_uppercase() } else { n.clone() }).collect();
            let key = format!("{:?}\0{}\0{}", p.kind(), if windows { p.to_native().to_uppercase() } else { String::new() }, names.join("\0"));
            (key, p.names().last().cloned())
        }
        Err(_) => (root.to_string_lossy().into_owned(), None),
    };
    let sum = Sha256::new().chain_update(computer.as_bytes()).chain_update([0u8]).chain_update(key.as_bytes()).finalize();
    let hash: String = sum.iter().take(6).map(|b| format!("{b:02x}")).collect();
    let leaf = leaf
        .filter(|n| ember_platform::projfs::windows_name_ok(n))
        .unwrap_or_else(|| "project".to_string());
    dir.join(hash).join(leaf)
}

/// A running projection and the directory made for it.
#[cfg(feature = "mount-projfs")]
struct ProjfsActive {
    projection: Mutex<Option<ember_platform::projfs::Projection>>,
    slot: PathBuf,
}

#[cfg(feature = "mount-projfs")]
#[async_trait]
impl ActiveMount for ProjfsActive {
    async fn unmount(self: Box<Self>) -> anyhow::Result<()> {
        let projection = self.projection.lock().unwrap().take();
        let res = match projection {
            Some(p) => tokio::task::spawn_blocking(move || p.stop()).await?.map_err(anyhow::Error::from),
            None => Ok(()),
        };
        // Only when empty: a root kept for changes that did not reach the node stays.
        let _ = std::fs::remove_dir(&self.slot);
        res
    }
}

#[cfg(feature = "mount-projfs")]
#[async_trait]
impl Mounter for ProjfsMounter {
    fn name(&self) -> &'static str {
        "projfs"
    }

    fn place(&self, computer: &str, root: &Path) -> Option<PathBuf> {
        let at = stable_dir(&self.dir, computer, root);
        // A projection starts in a new directory. A root kept for changes that did not reach the
        // node is still there from the last mount, so this one takes the next free slot beside it.
        if !at.exists() {
            return Some(at);
        }
        let (slot, leaf) = (at.parent()?, at.file_name()?);
        let hash = slot.file_name()?.to_str()?;
        (2..).map(|n| slot.with_file_name(format!("{hash}-{n}")).join(leaf)).find(|p| !p.exists())
    }

    async fn mount(&self, fs: Arc<RemoteFs>, at: &Path) -> anyhow::Result<Box<dyn ActiveMount>> {
        self.sweep().await;
        let (rt, root) = (tokio::runtime::Handle::current(), at.to_path_buf());
        let slot = at.parent().map(Path::to_path_buf).unwrap_or_else(|| at.to_path_buf());
        match tokio::task::spawn_blocking(move || ember_platform::projfs::Projection::start(fs, &root, rt)).await? {
            Ok(p) => Ok(Box::new(ProjfsActive { projection: Mutex::new(Some(p)), slot })),
            Err(e) => {
                let _ = std::fs::remove_dir(&slot);
                anyhow::bail!("ProjFS at {}: {e}", at.display())
            }
        }
    }

    async fn force_unmount(&self, _at: &Path) -> anyhow::Result<()> {
        // A projection is never left at a path this mounter reuses: each mount has a new one.
        Ok(())
    }
}

/// The mounter for `settings` on this platform and build.
pub fn mounter_for(settings: &MountSettings) -> Arc<dyn Mounter> {
    match settings.mechanism {
        #[cfg(feature = "mount-nfs")]
        Mechanism::Nfs => match Os::current() {
            Some(os) => Arc::new(NfsMounter { os }),
            None => Arc::new(NoMount),
        },
        #[cfg(feature = "mount-fuse")]
        Mechanism::Fuse if FUSE => Arc::new(FuseMounter { ttl: settings.cache.attr_ttl }),
        #[cfg(feature = "mount-projfs")]
        Mechanism::Projfs => Arc::new(ProjfsMounter::new(settings.mount_dir.clone())),
        _ => Arc::new(NoMount),
    }
}

// ---------------------------------------------------------------------------------------------
// Orchestration

/// Opens a computer's files for the mount; the `Duration` is the per-request deadline.
pub type NodeFsConnector = Arc<dyn Fn(&Computer, Duration) -> anyhow::Result<Arc<dyn NodeFs>> + Send + Sync>;

/// A computer's files as file work ([`WorkFs`], FR-X9j) on its work client
/// ([`super::work_client`]): over the transport through `dialer` (FR-X9h), with every call
/// bounded by the deadline. Use [`super::Computers::node_fs`] to get one with the server's own
/// dialer.
pub fn node_fs(dialer: Option<Dialer>) -> NodeFsConnector {
    Arc::new(move |c: &Computer, timeout: Duration| -> anyhow::Result<Arc<dyn NodeFs>> {
        Ok(Arc::new(WorkFs::new(super::work_client(c, dialer.as_ref())?, timeout)))
    })
}

/// [`node_fs`] without a transport: every computer fails to connect with a clear error (FR-X9h:
/// computers are reached over the transport only).
pub fn default_node_fs() -> NodeFsConnector {
    node_fs(None)
}

/// A project path as its node writes it (FR-X2a). Not UTF-8 means not a path a node sent.
fn node_path(p: &Path) -> Result<NodePath, NodePathError> {
    NodePath::parse(p.to_str().ok_or(NodePathError::Unsupported)?)
}

#[derive(Debug, thiserror::Error)]
pub enum MountError {
    #[error("project mount: {0} is not an absolute path")]
    NotAbsolute(PathBuf),
    #[error("project mount: {path} is already mounted from another computer ({other}); sessions on different computers cannot share a path")]
    Conflict { path: PathBuf, other: String },
    #[error("project mount: {path} cannot be used as a project path: {error}")]
    Unusable { path: PathBuf, error: NodePathError },
    #[error("project mount: {path} would contain or be inside the mount of {other}; nested project directories are not supported")]
    Nested { path: PathBuf, other: PathBuf },
    #[error("project mount: computer \"{computer}\" is unreachable: {error}")]
    Unreachable { computer: String, error: String },
    #[error("project mount: {path} does not exist on computer \"{computer}\"")]
    MissingOnNode { path: PathBuf, computer: String },
    #[error("project mount: {path} on computer \"{computer}\" is outside the directories its ember node allows (its roots)")]
    Forbidden { path: PathBuf, computer: String },
    #[error("project mount: {path} on computer \"{computer}\" is not a directory")]
    NotADirectory { path: PathBuf, computer: String },
    #[error("project mount: {0}")]
    MountPoint(#[from] cmd::MountPointError),
    #[error("project mount: mounting {path} failed: {error:#}")]
    Mount { path: PathBuf, error: anyhow::Error },
    /// No mount mechanism on this server, so the session's file tools would act on this
    /// server's disk instead of the computer's (FR-X1); the start is refused.
    #[error("cannot start this session on computer \"{computer}\": its file tools need a project mount, and this ember server has none ({reason}). Without it they would read and edit this server's disk instead of \"{computer}\"'s. Switch the session to the main server, or run an ember server built with the project mount (mount-nfs on macOS, mount-fuse on Linux, mount-projfs on Windows) without EMBER_MOUNT=off.")]
    Unavailable { computer: String, reason: String },
}

/// Why this server has no project mount, for [`MountError::Unavailable`].
pub fn unavailable_reason() -> String {
    let env = std::env::var(ENV_MOUNT).ok();
    if matches!(env.as_deref(), Some("off" | "0" | "false")) {
        return format!("{ENV_MOUNT}={} turns it off", env.unwrap_or_default());
    }
    match Os::current() {
        None => "this server's operating system has no supported mount client".into(),
        Some(_) if compiled_mechanism() == Mechanism::Off => {
            "it was built without the mount-nfs, mount-fuse or mount-projfs feature".into()
        }
        Some(_) => "the project mount could not be enabled at startup; see the server log".into(),
    }
}

struct Entry {
    /// Where the mount is on this server: the node path itself, or the mounter's directory.
    at: PathBuf,
    computer_id: String,
    computer_name: String,
    fs: Arc<RemoteFs>,
    active: Option<Box<dyn ActiveMount>>,
    users: HashSet<String>,
    /// Mount point directories this module created (outermost first), removed on unmount.
    created: Vec<PathBuf>,
    /// Since when no user's agent was live (the sweep unmounts after [`MountSettings::idle_grace`]).
    unused_since: Option<SystemTime>,
}

/// A mount, for listing.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MountInfo {
    pub path: PathBuf,
    pub computer_id: String,
    pub sessions: Vec<String>,
    pub outage: Option<String>,
}

/// All project mounts of this server.
pub struct ProjectMounts {
    mounter: Arc<dyn Mounter>,
    connect: NodeFsConnector,
    settings: MountSettings,
    os: Os,
    /// Held across mount/unmount so two starts never race on one path.
    entries: tokio::sync::Mutex<HashMap<PathBuf, Entry>>,
    /// Sync view for [`ProjectMounts::invalidate_all`] and [`ProjectMounts::covers`].
    index: Mutex<Vec<(PathBuf, Arc<RemoteFs>)>>,
    /// Per session: the outage start already reported to it.
    notified: Mutex<HashMap<String, SystemTime>>,
    /// Per session: `(where its mount is placed here, the node's root)` when the mount is not at
    /// the node's path. Sync, for the start request ([`ProjectMounts::placed_roots`]).
    placed: Mutex<HashMap<String, Vec<(PathBuf, PathBuf)>>>,
}

impl ProjectMounts {
    pub fn new(mounter: Arc<dyn Mounter>, connect: NodeFsConnector, settings: MountSettings) -> Arc<ProjectMounts> {
        Arc::new(ProjectMounts {
            mounter,
            connect,
            settings,
            os: Os::current().unwrap_or(Os::Linux),
            entries: tokio::sync::Mutex::new(HashMap::new()),
            index: Mutex::new(Vec::new()),
            notified: Mutex::new(HashMap::new()),
            placed: Mutex::new(HashMap::new()),
        })
    }

    /// From the environment, or `None` when mounting is off. `connect` opens a computer's
    /// file API: pass [`super::Computers::node_fs`] so peer-addressed computers mount too.
    pub fn from_env(connect: NodeFsConnector) -> Option<Arc<ProjectMounts>> {
        let settings = MountSettings::from_env();
        if settings.mechanism == Mechanism::Off {
            return None;
        }
        let mounter = mounter_for(&settings);
        tracing::info!(mechanism = mounter.name(), "project mount enabled");
        Some(Self::new(mounter, connect, settings))
    }

    pub fn settings(&self) -> &MountSettings {
        &self.settings
    }

    fn reindex(&self, entries: &HashMap<PathBuf, Entry>) {
        *self.index.lock().unwrap() = entries.iter().map(|(p, e)| (p.clone(), e.fs.clone())).collect();
    }

    /// The session's mount, when it is placed in a directory of its own (ProjFS on Windows): the
    /// directory and the node's root it shows. Empty for a mount at the node's path. The shim
    /// maps the agent's directory to the node's with it (FR-X8, `shim::remote_cwd`).
    pub fn placed_roots(&self, session_id: &str) -> Vec<(PathBuf, PathBuf)> {
        self.placed.lock().unwrap().get(session_id).cloned().unwrap_or_default()
    }

    fn set_placed(&self, session_id: &str, at: &Path, root: &Path) {
        let mut placed = self.placed.lock().unwrap();
        if at == root {
            placed.remove(session_id);
        } else {
            placed.insert(session_id.to_string(), vec![(at.to_path_buf(), root.to_path_buf())]);
        }
    }

    /// Whether `path` is served from a node right now.
    pub fn covers(&self, path: &Path) -> bool {
        self.index.lock().unwrap().iter().any(|(root, _)| path.starts_with(root))
    }

    /// Forget every cached attribute and content (after a command ran on a node).
    pub fn invalidate_all(&self) {
        for (_, fs) in self.index.lock().unwrap().iter() {
            fs.invalidate_all();
        }
    }

    pub async fn list(&self) -> Vec<MountInfo> {
        let entries = self.entries.lock().await;
        let mut out: Vec<MountInfo> = entries
            .iter()
            .map(|(p, e)| MountInfo {
                path: p.clone(),
                computer_id: e.computer_id.clone(),
                sessions: e.users.iter().cloned().collect(),
                outage: e.fs.health().map(|o| o.error),
            })
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    /// Make `root` (the session's cwd) on `computer` available here for `session_id`, and
    /// return where: the same path, or the directory the mounter placed it in
    /// ([`Mounter::place`]). Shares an existing mount that covers it.
    pub async fn acquire(&self, session_id: &str, computer: &Computer, root: &Path) -> Result<PathBuf, MountError> {
        // The node's path, read by the node's rules (FR-X2a): `/...` from a Unix node, `C:\...`
        // or `\\server\share\...` from Windows, whatever this server's own OS is.
        let node_root = node_path(root).map_err(|error| match error {
            NodePathError::NotAbsolute => MountError::NotAbsolute(root.into()),
            error => MountError::Unusable { path: root.into(), error },
        })?;
        let mut entries = self.entries.lock().await;

        // Already served?
        let covering = entries
            .iter()
            .find(|(p, _)| node_path(p).is_ok_and(|k| node_root.starts_with(&k)))
            .map(|(p, e)| (p.clone(), e.at.clone(), e.computer_id.clone(), e.computer_name.clone()));
        if let Some((path, at, computer_id, computer_name)) = covering {
            if computer_id != computer.id {
                return Err(MountError::Conflict { path, other: computer_name });
            }
            if let Some(e) = entries.get_mut(&path) {
                e.users.insert(session_id.to_string());
                e.unused_since = None;
            }
            // A session uses one mount at a time.
            self.leave_others(&mut entries, session_id, &path).await;
            self.set_placed(session_id, &at, &path);
            let below = node_path(&path).ok().and_then(|k| node_root.strip_prefix(&k)).unwrap_or_default();
            return Ok(below.iter().fold(at, |p, name| p.join(name)));
        }
        if let Some(inner) = entries.keys().find(|p| node_path(p).is_ok_and(|k| k.starts_with(&node_root))) {
            return Err(MountError::Nested { path: root.into(), other: inner.clone() });
        }
        self.leave_others(&mut entries, session_id, root).await;

        // The directory must exist on the node.
        let node = (self.connect)(computer, self.settings.cache.op_timeout)
            .map_err(|e| MountError::Unreachable { computer: computer.name.clone(), error: format!("{e:#}") })?;
        let fs = Arc::new(RemoteFs::new(node, root.to_path_buf(), self.settings.cache.clone()));
        match fs.getattr(ROOT_ID).await {
            Ok(a) if a.kind == FileKind::Dir => {}
            Ok(_) => return Err(MountError::NotADirectory { path: root.into(), computer: computer.name.clone() }),
            Err(FsErr::NoEnt) => {
                return Err(MountError::MissingOnNode { path: root.into(), computer: computer.name.clone() })
            }
            Err(FsErr::Access | FsErr::Perm) => {
                return Err(MountError::Forbidden { path: root.into(), computer: computer.name.clone() })
            }
            Err(e) => return Err(MountError::Unreachable { computer: computer.name.clone(), error: e.to_string() }),
        }

        // Prepare the mount point here (a placed mount's directory is the mounter's).
        let (at, created) = match self.mounter.place(&computer.id, root) {
            Some(at) => (at, Vec::new()),
            None => (root.to_path_buf(), self.prepare_mount_point(root).await?),
        };
        match self.mounter.mount(fs.clone(), &at).await {
            Ok(active) => {
                tracing::info!(path = %root.display(), at = %at.display(), computer = %computer.name, mechanism = self.mounter.name(), "project mounted");
                entries.insert(
                    root.to_path_buf(),
                    Entry {
                        at: at.clone(),
                        computer_id: computer.id.clone(),
                        computer_name: computer.name.clone(),
                        fs,
                        active: Some(active),
                        users: HashSet::from([session_id.to_string()]),
                        created,
                        unused_since: None,
                    },
                );
                self.reindex(&entries);
                self.set_placed(session_id, &at, root);
                Ok(at)
            }
            Err(error) => {
                remove_dirs(&created);
                Err(MountError::Mount { path: root.into(), error })
            }
        }
    }

    async fn prepare_mount_point(&self, root: &Path) -> Result<Vec<PathBuf>, MountError> {
        let (os, shadow) = (self.os, self.settings.allow_shadow);
        let inspect = |root: PathBuf| async move {
            tokio::task::spawn_blocking(move || cmd::inspect(os, &root, shadow))
                .await
                .unwrap_or_else(|e| Err(cmd::MountPointError::NotADirectory(PathBuf::from(e.to_string()))))
        };
        let mut state = inspect(root.to_path_buf()).await?;
        if state == MountPoint::Mounted {
            // Left over from a crashed run (we hold no entry for it).
            tracing::warn!(path = %root.display(), "removing a stale mount");
            if let Err(e) = self.mounter.force_unmount(root).await {
                return Err(MountError::Mount { path: root.into(), error: e });
            }
            state = inspect(root.to_path_buf()).await?;
            if state == MountPoint::Mounted {
                return Err(MountError::Mount {
                    path: root.into(),
                    error: anyhow::anyhow!("something else is mounted there"),
                });
            }
        }
        match state {
            MountPoint::Ready | MountPoint::Mounted => Ok(Vec::new()),
            MountPoint::Create(dirs) => {
                let mut created = Vec::new();
                for d in dirs {
                    if let Err(e) = std::fs::create_dir(&d) {
                        if e.kind() != std::io::ErrorKind::AlreadyExists {
                            remove_dirs(&created);
                            return Err(cmd::MountPointError::NeedsSetup {
                                path: root.into(),
                                reason: format!("{}: {e}", d.display()),
                                hint: cmd::setup_hint(self.os, root),
                            }
                            .into());
                        }
                    } else {
                        created.push(d);
                    }
                }
                Ok(created)
            }
        }
    }

    /// Remove `session_id` from every mount other than `keep`, unmounting those left unused.
    async fn leave_others(&self, entries: &mut HashMap<PathBuf, Entry>, session_id: &str, keep: &Path) {
        self.placed.lock().unwrap().remove(session_id);
        let mut empty = Vec::new();
        for (p, e) in entries.iter_mut() {
            if p != keep && e.users.remove(session_id) && e.users.is_empty() {
                empty.push(p.clone());
            }
        }
        for p in empty {
            self.unmount_entry(entries, &p).await;
        }
    }

    async fn unmount_entry(&self, entries: &mut HashMap<PathBuf, Entry>, path: &Path) {
        let Some(mut e) = entries.remove(path) else { return };
        if let Some(active) = e.active.take() {
            match active.unmount().await {
                Ok(()) => tracing::info!(path = %path.display(), "project unmounted"),
                Err(err) => tracing::warn!(path = %path.display(), "unmounting failed: {err:#}"),
            }
        }
        remove_dirs(&e.created);
        self.reindex(entries);
    }

    /// The session no longer needs its mount (switched away, deleted). Unmounts at once when it
    /// was the last user.
    pub async fn release(&self, session_id: &str) {
        let mut entries = self.entries.lock().await;
        self.leave_others(&mut entries, session_id, Path::new("")).await;
        self.notified.lock().unwrap().remove(session_id);
    }

    /// Unmount mounts none of whose sessions has had a live agent for longer than the grace
    /// period (idle release, exit, deletion). Call periodically. Users are not dropped here: a
    /// session between mounting and its agent starting is not live yet.
    pub async fn sweep<F, Fut>(&self, is_live: F)
    where
        F: Fn(String) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let mut entries = self.entries.lock().await;
        let now = SystemTime::now();
        let mut expired = Vec::new();
        for (p, e) in entries.iter_mut() {
            let mut any_live = false;
            for u in e.users.iter() {
                if u.starts_with(CALL_USER_PREFIX) || is_live(u.clone()).await {
                    any_live = true;
                    break;
                }
            }
            if any_live {
                e.unused_since = None;
                continue;
            }
            let since = *e.unused_since.get_or_insert(now);
            if now.duration_since(since).unwrap_or_default() >= self.settings.idle_grace {
                expired.push(p.clone());
            }
        }
        for p in expired {
            self.unmount_entry(&mut entries, &p).await;
        }
    }

    /// Unmount everything (server shutdown).
    pub async fn shutdown(&self) {
        let mut entries = self.entries.lock().await;
        let all: Vec<PathBuf> = entries.keys().cloned().collect();
        for p in all {
            self.unmount_entry(&mut entries, &p).await;
        }
    }

    /// A one-time notice for the session when its mount's computer is unreachable.
    pub fn outage_notice(&self, session_id: &str) -> Option<String> {
        // `try_lock`: never wait on a mount in progress from a sync hook.
        let entries = self.entries.try_lock().ok()?;
        let (path, e) = entries.iter().find(|(_, e)| e.users.contains(session_id))?;
        let outage = e.fs.health()?;
        let mut notified = self.notified.lock().unwrap();
        if notified.get(session_id) == Some(&outage.since) {
            return None;
        }
        notified.insert(session_id.to_string(), outage.since);
        Some(format!(
            "[Ember system notice] The project files at {} on computer \"{}\" are unreachable right now \
             ({}). Read, Edit, Write, Glob and Grep on them fail with I/O or timeout errors until the \
             computer is back; do not retry in a loop; tell the user.",
            path.display(),
            e.computer_name,
            outage.error
        ))
    }
}

fn remove_dirs(created: &[PathBuf]) {
    for d in created.iter().rev() {
        let _ = std::fs::remove_dir(d);
    }
}

// ---------------------------------------------------------------------------------------------
// Control socket for the `ember-exec` shim

/// The subdirectory of the socket directory for the sockets agents reach (SPEC FR-D3a, FR-A11).
pub const AGENT_SOCKETS: &str = "agent";

/// A private datagram socket the shim notifies after each remote command (`invalidate`).
pub struct CtlSocket {
    pub path: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl CtlSocket {
    /// Bind `agent/mount-<12 hex>.sock` in the per-user socket directory (SPEC FR-D3a), which
    /// is private to this user (0700) and short enough for `sun_path` whatever `TMPDIR` is. The
    /// agent sandbox hides the socket directory but lets agents reach [`AGENT_SOCKETS`], because
    /// `ember-exec` runs inside it (FR-A11).
    /// `sockets` replaces the per-user socket directory (tests give their own).
    #[cfg(unix)]
    pub fn start(mounts: std::sync::Weak<ProjectMounts>, sockets: Option<&Path>) -> anyhow::Result<Option<CtlSocket>> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let name = format!("mount-{}.sock", &id[..12]);
        let path = match sockets {
            Some(dir) => ember_platform::socket::socket_path_under_in(dir, AGENT_SOCKETS, &name)?,
            None => ember_platform::socket::socket_path_under(AGENT_SOCKETS, &name)?,
        };
        let sock = tokio::net::UnixDatagram::bind(&path)?;
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                let Ok(n) = sock.recv(&mut buf).await else { break };
                let Some(mounts) = mounts.upgrade() else { break };
                if buf[..n].starts_with(b"invalidate") {
                    mounts.invalidate_all();
                }
            }
        });
        Ok(Some(CtlSocket { path, task }))
    }

    /// None: no Unix datagram socket here, and the mount there (a ProjFS projection) keeps no
    /// attribute cache for the `ember-exec` shim to drop.
    #[cfg(not(unix))]
    pub fn start(_mounts: std::sync::Weak<ProjectMounts>, _sockets: Option<&Path>) -> anyhow::Result<Option<CtlSocket>> {
        Ok(None)
    }
}

impl Drop for CtlSocket {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Shim side: tell the server that a command ran (best effort, never blocks).
#[cfg(unix)]
pub fn notify_invalidate(ctl: &Path) {
    if let Ok(s) = std::os::unix::net::UnixDatagram::unbound() {
        let _ = s.set_nonblocking(true);
        let _ = s.send_to(b"invalidate", ctl);
    }
}

#[cfg(not(unix))]
pub fn notify_invalidate(_ctl: &Path) {}

#[cfg(test)]
pub(crate) mod tests {
    use super::remote_fs::tests::FakeNode;
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn fr_d3_fuse_is_chosen_only_where_it_is_built_and_the_driver_has_it() {
        let auto = MountSettings::from_vars(|_| None);
        if FUSE {
            assert_eq!(auto.mechanism, Mechanism::Fuse);
        } else {
            assert_ne!(auto.mechanism, Mechanism::Fuse);
        }
        let asked = MountSettings::from_vars(|k| (k == ENV_MOUNT).then(|| "fuse".to_string()));
        assert_eq!(asked.mechanism, Mechanism::Fuse);
        let m = mounter_for(&asked);
        assert_eq!(m.name(), if FUSE { "fuse" } else { "none" }, "no FUSE mounter where it cannot mount");
    }

    /// Records mounts instead of calling the kernel.
    #[derive(Default)]
    struct FakeMounter {
        mounted: Arc<Mutex<Vec<PathBuf>>>,
        unmounts: Arc<AtomicUsize>,
        fail: bool,
        /// Like ProjFS: mounts in a directory of its own under this one, not at the node's path.
        place_in: Option<PathBuf>,
    }

    struct FakeActive {
        at: PathBuf,
        mounted: Arc<Mutex<Vec<PathBuf>>>,
        unmounts: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ActiveMount for FakeActive {
        async fn unmount(self: Box<Self>) -> anyhow::Result<()> {
            self.mounted.lock().unwrap().retain(|p| p != &self.at);
            self.unmounts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[async_trait]
    impl Mounter for FakeMounter {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn place(&self, _computer: &str, root: &Path) -> Option<PathBuf> {
            Some(self.place_in.as_ref()?.join(root.file_name()?))
        }

        async fn mount(&self, _fs: Arc<RemoteFs>, at: &Path) -> anyhow::Result<Box<dyn ActiveMount>> {
            anyhow::ensure!(!self.fail, "mount_nfs: permission denied");
            if self.place_in.is_some() {
                std::fs::create_dir_all(at).unwrap();
            }
            assert!(at.is_dir(), "the mount point exists before mounting");
            self.mounted.lock().unwrap().push(at.into());
            Ok(Box::new(FakeActive { at: at.into(), mounted: self.mounted.clone(), unmounts: self.unmounts.clone() }))
        }

        async fn force_unmount(&self, _at: &Path) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn computer(id: &str) -> Computer {
        Computer { id: id.into(), name: format!("{id}-name"), created_at: 0, peer: None }
    }

    /// Project mounts over a fake node and a fake mounter; `base` is a temp directory that
    /// exists on both, with `proj`, `proj/sub` and `other` only on the node.
    pub(crate) struct Fx {
        pub(crate) mounts: Arc<ProjectMounts>,
        pub(crate) mounted: Arc<Mutex<Vec<PathBuf>>>,
        pub(crate) unmounts: Arc<AtomicUsize>,
        pub(crate) node: Arc<FakeNode>,
        pub(crate) base: PathBuf,
        _dir: tempfile::TempDir,
    }

    pub(crate) fn fx(fail: bool) -> Fx {
        fx_with(fail, false)
    }

    /// With `placed`, the mounter mounts under `<base>/mounts` instead of at the node's path.
    pub(crate) fn fx_with(fail: bool, placed: bool) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let node = FakeNode::new(base.to_str().unwrap());
        // The node has the project dirs; the server (the tempdir) does not, except `base`.
        for p in ["proj", "proj/sub", "other"] {
            node.put_dir(base.join(p).to_str().unwrap());
        }
        let m = FakeMounter { fail, place_in: placed.then(|| base.join("mounts")), ..Default::default() };
        let (mounted, unmounts) = (m.mounted.clone(), m.unmounts.clone());
        let n2 = node.clone();
        let connect: NodeFsConnector = Arc::new(move |c: &Computer, _t: Duration| {
            anyhow::ensure!(c.id != "down", "connection refused");
            Ok(n2.clone() as Arc<dyn NodeFs>)
        });
        let mut settings = MountSettings::from_vars(|_| None);
        settings.idle_grace = Duration::ZERO;
        // Long TTL: tests see changes only through explicit invalidation.
        settings.cache.attr_ttl = Duration::from_secs(60);
        Fx { mounts: ProjectMounts::new(Arc::new(m), connect, settings), mounted, unmounts, node, base, _dir: dir }
    }

    #[tokio::test]
    async fn mounts_at_the_same_path_shares_and_unmounts_when_unused() {
        let f = fx(false);
        let proj = f.base.join("proj");
        let pi = computer("pi");
        f.mounts.acquire("s1", &pi, &proj).await.unwrap();
        assert_eq!(*f.mounted.lock().unwrap(), std::slice::from_ref(&proj));
        assert!(proj.is_dir(), "the mount point was created");
        assert!(f.mounts.covers(&proj.join("src/main.rs")));
        // A second session in the same project (or below it) shares the mount.
        f.mounts.acquire("s2", &pi, &proj.join("sub")).await.unwrap();
        assert_eq!(f.mounted.lock().unwrap().len(), 1);

        f.mounts.release("s1").await;
        assert_eq!(f.unmounts.load(Ordering::SeqCst), 0, "s2 still uses it");
        f.mounts.release("s2").await;
        assert_eq!(f.unmounts.load(Ordering::SeqCst), 1);
        assert!(!proj.exists(), "the created mount point is removed again");
        assert!(!f.mounts.covers(&proj));
    }

    /// FR-X8 on Windows: a mounter that places its mount (ProjFS) gets a directory of its own,
    /// `acquire` returns it (and a path below it for a session below the root), and the node's
    /// path is not created on this server.
    #[tokio::test]
    async fn fr_x8_a_placed_mount_is_returned_and_the_node_path_is_left_alone() {
        let f = fx_with(false, true);
        let proj = f.base.join("proj");
        let pi = computer("pi");
        let at = f.mounts.acquire("call", &pi, &proj).await.unwrap();
        assert_eq!(at, f.base.join("mounts").join("proj"));
        assert_eq!(*f.mounted.lock().unwrap(), std::slice::from_ref(&at));
        assert!(!proj.exists(), "nothing is made at the node's path");
        assert!(f.mounts.covers(&proj.join("src")), "covered by the node's path");
        let below = f.mounts.acquire("s2", &pi, &proj.join("sub")).await.unwrap();
        assert_eq!(below, at.join("sub"));
        assert_eq!(f.mounted.lock().unwrap().len(), 1, "shared");
        f.mounts.release("call").await;
        f.mounts.release("s2").await;
        assert_eq!(f.unmounts.load(Ordering::SeqCst), 1);
        // A node path from a Unix node is absolute on the node even where `/x` is not (Windows).
        let e = f.mounts.acquire("s3", &pi, Path::new("rel/proj")).await.unwrap_err();
        assert!(matches!(e, MountError::NotAbsolute(_)), "{e}");
    }

    #[cfg(feature = "mount-projfs")]
    #[test]
    fn fr_x8_the_placed_directory_is_stable_per_computer_and_path() {
        let base = Path::new("/m");
        let a = stable_dir(base, "pi", Path::new("/Users/a/proj"));
        assert_eq!(a, stable_dir(base, "pi", Path::new("/Users/a/proj")), "the same project, the same directory");
        assert_eq!(a.parent().and_then(Path::parent), Some(base));
        assert_eq!(a.file_name().and_then(|n| n.to_str()), Some("proj"), "the project's own name last");
        assert_ne!(a, stable_dir(base, "mac", Path::new("/Users/a/proj")), "another computer");
        assert_ne!(a, stable_dir(base, "pi", Path::new("/Users/b/proj")), "another path");
        // A Windows node's path is the same place whatever its case or separators.
        let w = |p: &str| stable_dir(base, "win", Path::new(p)).parent().map(Path::to_path_buf);
        assert_eq!(w(r"C:\Work\Proj"), w("c:/work/proj"));
        assert_ne!(w(r"C:\Work\Proj"), w(r"D:\Work\Proj"));
        // A name Windows cannot hold falls back to `project`.
        let odd = stable_dir(base, "pi", Path::new("/x/bad."));
        assert_eq!(odd.file_name().and_then(|n| n.to_str()), Some("project"));
    }

    #[tokio::test]
    async fn fr_x8_a_session_knows_where_its_mount_was_placed() {
        let f = fx_with(false, true);
        let proj = f.base.join("proj");
        let pi = computer("pi");
        let at = f.mounts.acquire("s1", &pi, &proj).await.unwrap();
        assert_eq!(f.mounts.placed_roots("s1"), vec![(at.clone(), proj.clone())]);
        // A second session on a shared mount has it too, with the mount's root, not its cwd.
        f.mounts.acquire("s2", &pi, &proj.join("sub")).await.unwrap();
        assert_eq!(f.mounts.placed_roots("s2"), vec![(at, proj)]);
        assert!(f.mounts.placed_roots("other").is_empty());
        f.mounts.release("s1").await;
        assert!(f.mounts.placed_roots("s1").is_empty());
        // A mount at the node's path is not placed.
        let g = fx(false);
        g.mounts.acquire("s", &pi, &g.base.join("proj")).await.unwrap();
        assert!(g.mounts.placed_roots("s").is_empty());
    }

    #[tokio::test]
    async fn conflicts_and_nesting_are_refused() {
        let f = fx(false);
        let proj = f.base.join("proj");
        f.mounts.acquire("s1", &computer("pi"), &proj).await.unwrap();
        let e = f.mounts.acquire("s2", &computer("mac"), &proj).await.unwrap_err();
        assert!(matches!(e, MountError::Conflict { .. }), "{e}");
        let e = f.mounts.acquire("s3", &computer("pi"), &f.base).await.unwrap_err();
        assert!(matches!(e, MountError::Nested { .. }), "{e}");
        let e = f.mounts.acquire("s4", &computer("pi"), Path::new("rel")).await.unwrap_err();
        assert!(matches!(e, MountError::NotAbsolute(_)));
        // FR-X2a: a `..` is refused, not resolved, so it cannot step out of a mount it names.
        let e = f.mounts.acquire("s5", &computer("pi"), &proj.join("..").join("proj")).await.unwrap_err();
        assert!(matches!(e, MountError::Unusable { error: NodePathError::Dotdot, .. }), "{e}");
    }

    #[tokio::test]
    async fn moving_a_session_to_another_project_releases_the_old_mount() {
        let f = fx(false);
        let pi = computer("pi");
        f.mounts.acquire("s1", &pi, &f.base.join("proj")).await.unwrap();
        f.mounts.acquire("s1", &pi, &f.base.join("other")).await.unwrap();
        assert_eq!(*f.mounted.lock().unwrap(), [f.base.join("other")]);
        assert_eq!(f.unmounts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn clear_errors_for_missing_dirs_unreachable_nodes_and_failed_mounts() {
        let f = fx(false);
        let e = f.mounts.acquire("s", &computer("pi"), &f.base.join("nope")).await.unwrap_err();
        assert!(matches!(e, MountError::MissingOnNode { .. }), "{e}");
        assert!(e.to_string().contains("does not exist on computer \"pi-name\""), "{e}");
        let e = f.mounts.acquire("s", &computer("down"), &f.base.join("proj")).await.unwrap_err();
        assert!(e.to_string().contains("\"down-name\" is unreachable"), "{e}");
        f.node.down.store(true, Ordering::SeqCst);
        let e = f.mounts.acquire("s", &computer("pi"), &f.base.join("proj")).await.unwrap_err();
        assert!(matches!(e, MountError::Unreachable { .. }), "{e}");

        let f = fx(true);
        let e = f.mounts.acquire("s", &computer("pi"), &f.base.join("proj")).await.unwrap_err();
        assert!(e.to_string().contains("permission denied"), "{e}");
        assert!(!f.base.join("proj").exists(), "a failed mount leaves no directory behind");
    }

    #[tokio::test]
    async fn a_non_empty_local_directory_is_not_hidden() {
        let f = fx(false);
        let proj = f.base.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("local.txt"), "mine").unwrap();
        let e = f.mounts.acquire("s", &computer("pi"), &proj).await.unwrap_err();
        assert!(e.to_string().contains("EMBER_MOUNT_SHADOW"), "{e}");
        assert!(f.mounted.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn fr_x8_a_server_cli_call_holds_its_mount_until_it_releases() {
        let f = fx(false);
        let call = format!("{CALL_USER_PREFIX}call-1");
        f.mounts.acquire(&call, &computer("pi"), &f.base.join("proj")).await.unwrap();
        f.mounts.sweep(|_| async { false }).await;
        assert_eq!(f.unmounts.load(Ordering::SeqCst), 0, "a running call is not idle");
        f.mounts.release(&call).await;
        assert_eq!(f.unmounts.load(Ordering::SeqCst), 1, "the call was the last user");
    }

    #[tokio::test]
    async fn sweep_unmounts_when_no_session_is_live() {
        let f = fx(false);
        f.mounts.acquire("live", &computer("pi"), &f.base.join("proj")).await.unwrap();
        f.mounts.acquire("dead", &computer("pi"), &f.base.join("proj")).await.unwrap();
        f.mounts.sweep(|s| async move { s == "live" }).await;
        assert_eq!(f.unmounts.load(Ordering::SeqCst), 0, "one live session keeps it");
        assert_eq!(f.mounts.list().await[0].sessions.len(), 2);
        f.mounts.sweep(|_| async { false }).await;
        assert_eq!(f.unmounts.load(Ordering::SeqCst), 1, "no live session for the (zero) grace period");
        assert!(f.mounts.list().await.is_empty());
    }

    #[tokio::test]
    async fn outage_is_reported_once_per_outage() {
        let f = fx(false);
        let proj = f.base.join("proj");
        f.mounts.acquire("s", &computer("pi"), &proj).await.unwrap();
        assert!(f.mounts.outage_notice("s").is_none());
        f.node.down.store(true, Ordering::SeqCst);
        // Any file access through the mount notices the outage.
        let fs = f.mounts.index.lock().unwrap()[0].1.clone();
        fs.invalidate_all();
        assert!(fs.getattr(ROOT_ID).await.is_err());
        let n = f.mounts.outage_notice("s").unwrap();
        assert!(n.contains("unreachable") && n.contains("pi-name"), "{n}");
        assert!(f.mounts.outage_notice("s").is_none(), "only once");
        assert!(f.mounts.outage_notice("other").is_none());
    }

    #[tokio::test]
    async fn ctl_socket_invalidates_caches() {
        let f = fx(false);
        let proj = f.base.join("proj");
        f.node.put_file(proj.join("a").to_str().unwrap(), b"1");
        f.mounts.acquire("s", &computer("pi"), &proj).await.unwrap();
        let fs = f.mounts.index.lock().unwrap()[0].1.clone();
        let a = fs.lookup(ROOT_ID, std::ffi::OsStr::new("a")).await.unwrap();
        assert_eq!(fs.read(a.id, 0, 10).await.unwrap().0, b"1");
        f.node.put_file(proj.join("a").to_str().unwrap(), b"2");

        let sockets = ember_platform::test_support::ScratchSocketDir::new();
        let ctl = CtlSocket::start(Arc::downgrade(&f.mounts), Some(sockets.path())).unwrap().unwrap();
        notify_invalidate(&ctl.path);
        let mut seen = Vec::new();
        for _ in 0..50 {
            seen = fs.read(a.id, 0, 10).await.unwrap().0;
            if seen == b"2" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(seen, b"2");
    }

    /// The control socket is in the socket directory's `agent/`, never under `TMPDIR` or the data
    /// dir, fits `sun_path`, and is removed when the socket is dropped (SPEC FR-D3a). The test's
    /// socket directory is inside the repository.
    #[cfg(unix)]
    #[tokio::test]
    async fn fr_d3a_ctl_socket_lives_in_the_socket_dir() {
        let f = fx(false);
        let sockets = ember_platform::test_support::ScratchSocketDir::new();
        let ctl = CtlSocket::start(Arc::downgrade(&f.mounts), Some(sockets.path())).unwrap().unwrap();
        let path = ctl.path.clone();
        assert_eq!(path.parent(), Some(sockets.path().join(AGENT_SOCKETS).as_path()));
        assert!(path.file_name().unwrap().to_str().unwrap().starts_with("mount-"), "{}", path.display());
        assert!(path.as_os_str().len() <= ember_platform::socket::max_path_len());
        assert!(path.exists());
        drop(ctl);
        assert!(!path.exists(), "dropping the socket removes its file");
    }

    #[test]
    fn settings_from_env() {
        let s = MountSettings::from_vars(|k| match k {
            ENV_MOUNT => Some("off".into()),
            ENV_TTL_MS => Some("250".into()),
            ENV_SHADOW => Some("1".into()),
            ENV_MOUNT_DIR => Some("/srv/ember/mounts".into()),
            _ => None,
        });
        assert_eq!(s.mount_dir, PathBuf::from("/srv/ember/mounts"));
        assert_eq!(MountSettings::from_vars(|_| None).mount_dir, std::env::temp_dir().join("ember-mounts"));
        assert_eq!(MountSettings::from_vars(|k| (k == ENV_MOUNT).then(|| "projfs".into())).mechanism, Mechanism::Projfs);
        assert_eq!(s.mechanism, Mechanism::Off);
        assert_eq!(s.cache.attr_ttl, Duration::from_millis(250));
        assert!(s.allow_shadow);
        assert!(s.cache.op_timeout < cmd::NfsOptions::new(1).worst_case_wait());
        assert_eq!(MountSettings::from_vars(|k| (k == ENV_MOUNT).then(|| "nfs".into())).mechanism, Mechanism::Nfs);
    }

    #[test]
    fn fr_x2_auto_mechanism_picks_the_compiled_in_mount() {
        // Linux: FUSE when compiled in (no root needed), else NFS (needs root to mount there).
        assert_eq!(auto_mechanism(Some(Os::Linux), true, true), Mechanism::Fuse);
        assert_eq!(auto_mechanism(Some(Os::Linux), false, true), Mechanism::Fuse);
        assert_eq!(auto_mechanism(Some(Os::Linux), true, false), Mechanism::Nfs);
        // macOS: NFS; FUSE is Linux only here (macFUSE is not used).
        assert_eq!(auto_mechanism(Some(Os::MacOs), true, false), Mechanism::Nfs);
        assert_eq!(auto_mechanism(Some(Os::MacOs), true, true), Mechanism::Nfs);
        assert_eq!(auto_mechanism(Some(Os::MacOs), false, true), Mechanism::Off);
        // Nothing compiled in, or an OS without a mount client here (Windows): Off.
        assert_eq!(auto_mechanism(Some(Os::MacOs), false, false), Mechanism::Off);
        assert_eq!(auto_mechanism(Some(Os::Linux), false, false), Mechanism::Off);
        assert_eq!(auto_mechanism(None, true, true), Mechanism::Off);
    }

    #[test]
    fn fr_x2_default_settings_use_the_mount_this_build_has() {
        let want = auto_mechanism(Os::current(), cfg!(feature = "mount-nfs"), cfg!(feature = "mount-fuse"));
        assert_eq!(compiled_mechanism(), want);
        assert_eq!(MountSettings::from_vars(|_| None).mechanism, want);
        if cfg!(all(feature = "mount-nfs", target_os = "macos")) {
            assert_eq!(want, Mechanism::Nfs);
        }
        if cfg!(all(feature = "mount-fuse", target_os = "linux")) {
            assert_eq!(want, Mechanism::Fuse);
        }
        // The chosen mechanism has a real mounter, not the one that always fails.
        let m = mounter_for(&MountSettings::from_vars(|_| None));
        let name = match want {
            Mechanism::Off => "none",
            Mechanism::Nfs => "nfs",
            Mechanism::Fuse => "fuse",
        };
        assert_eq!(m.name(), name);
        // `EMBER_MOUNT=off` still turns it off (and remote Claude Code sessions are then refused).
        assert_eq!(MountSettings::from_vars(|k| (k == ENV_MOUNT).then(|| "off".into())).mechanism, Mechanism::Off);
    }
}
