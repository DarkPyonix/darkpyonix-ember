//! The node's side of the CLIs registered on the server (SPEC `FR-X8`).
//!
//! A registered CLI is never installed or logged in on a node: it runs on ember-server. The
//! server names the registered commands in the work that starts a process
//! (`ExecStart.server_clis`, `TermCreate.server_clis`). For that work the node makes a directory
//! of shims, one per name, each a link to the `ember-server-cli` binary, and puts it in front of
//! the process's `PATH`, with a socket of that work's own in the per-user socket directory (`FR-D3a`)
//! ([`ServerCliShims::prepare`]). A shim that runs connects to the socket and sends a
//! `server_cli` call. The socket names the work: the node replaces the call's origin with its
//! work id, sets its directory relative
//! to the work's project root (the server runs the CLI in that directory of the project folder,
//! which it sees through its project mount over the node's file work), opens a stream to the
//! server on its work connection and relays the frames both ways; it never resolves or runs the
//! command itself (`docs/design/NODE-WORK.md`, "Calls from the node"). A call from outside the
//! project folder is refused here with `FORBIDDEN_PATH`.
//!
//! The stream goes back on the connection the work came in on: [`ServerCliShims::prepare`] takes
//! the opener of that connection ([`opener`]), or, for a node composed into the server's process,
//! the server's own opener, and every call of that work's shims uses it.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ember_network::transport::{BiStream, Connection};
use ember_network::work::{self as wire, input, Cancel, Encoding, Input, Output, RefusalCode, Work, WorkContext};
use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

pub use ember_network::work::server_cli::{refusal_exit_code, shim_hello, ENV_SOCKET};

/// The shim binary, installed beside `ember-node`.
pub const SHIM_BIN: &str = "ember-server-cli";

/// Opens a stream to the server that sent the work, on the connection the work came in on.
pub type OpenCall = Arc<dyn Fn() -> BoxFuture<'static, io::Result<BiStream>> + Send + Sync>;

/// The shim's binary installed beside the running program (`ember-node`, or `ember-server` for
/// its composed node), when it is there.
pub fn shim_beside_current_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let shim = exe.parent()?.join(format!("{SHIM_BIN}{}", std::env::consts::EXE_SUFFIX));
    shim.is_file().then_some(shim)
}

/// The opener for the work connection the server dialed: the node opens the call's stream on it.
pub fn opener(connection: Connection) -> OpenCall {
    Arc::new(move || {
        let connection = connection.clone();
        Box::pin(async move { connection.open_bi().await.map_err(io::Error::other) })
    })
}

/// The shims of the node whose state directory is `state_dir` ([`ServerCliShims::for_node`]), with
/// their sockets in `sockets`, else in the per-user socket directory.
/// `shim_exe` is the installed `ember-server-cli` ([`shim_beside_current_exe`]). Without a state
/// directory or that binary the node makes no shims, and a registered name runs on the node as
/// any other command; the reason is logged.
pub fn start(state_dir: Option<&Path>, sockets: Option<PathBuf>, shim_exe: Option<PathBuf>) -> Option<Arc<ServerCliShims>> {
    let Some(state_dir) = state_dir else {
        tracing::warn!("no state directory, so the CLIs registered on the server run on this node as any other command");
        return None;
    };
    let Some(shim_exe) = shim_exe else {
        tracing::warn!("{SHIM_BIN} is not installed beside this program, so the CLIs registered on the server run on this node as any other command");
        return None;
    };
    Some(ServerCliShims::for_node(state_dir, sockets, shim_exe))
}

/// Whether `name` can be a shim's file name: the command names ember-server registers
/// (`[A-Za-z0-9][A-Za-z0-9._-]*`, at most 128 bytes).
fn valid_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name.len() <= 128
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

struct Prepared {
    dir: PathBuf,
    #[cfg(unix)]
    socket: PathBuf,
    /// The loop accepting calls on the work's socket; aborting it closes the socket.
    accept: tokio::task::JoinHandle<()>,
}

/// What a work's socket stands for: the work whose process reaches it, that work's project
/// folder, and the opener of the connection the work came in on.
#[derive(Clone)]
pub struct Origin {
    pub work_id: Vec<u8>,
    pub project_root: PathBuf,
    open: OpenCall,
}

/// The shims of the work running on this node, each work with its own socket.
pub struct ServerCliShims {
    /// One directory of shims per work id under this one.
    root: PathBuf,
    /// The socket directory; `None` is the per-user one (SPEC `FR-D3a`). Unread on Windows, whose
    /// pipes have no directory.
    sockets: Option<PathBuf>,
    /// The `ember-server-cli` binary each shim links to.
    shim_exe: PathBuf,
    /// Work id to its shim directory and the loop serving its socket.
    work: Mutex<HashMap<Vec<u8>, Prepared>>,
}

impl ServerCliShims {
    /// `root` is a directory only the node's user can open (the node's state directory);
    /// `sockets` is the socket directory (`None`: the per-user one, SPEC `FR-D3a`), apart from
    /// `root` because a state directory can be longer than a socket path may be; `shim_exe` is the
    /// installed `ember-server-cli`.
    pub fn new(root: PathBuf, sockets: Option<PathBuf>, shim_exe: PathBuf) -> Arc<Self> {
        Arc::new(Self { root, sockets, shim_exe, work: Mutex::new(HashMap::new()) })
    }

    /// The shims of the node whose state directory is `state_dir`: their directories are
    /// under `<state dir>/server-cli`, their sockets in `sockets`.
    pub fn for_node(state_dir: &Path, sockets: Option<PathBuf>, shim_exe: PathBuf) -> Arc<Self> {
        Self::new(state_dir.join("server-cli"), sockets, shim_exe)
    }

    /// The variables to add to the environment of the process that `work_id` starts, so that
    /// each command of `clis` runs on the server; its calls open their streams with `open`.
    /// `path` is the `PATH` the process would have had. The work's socket is bound here and
    /// served on the current Tokio runtime until [`ServerCliShims::release`]. No commands, or no
    /// absolute project root: no variables, and nothing on disk.
    pub fn prepare(
        &self,
        work_id: &[u8],
        clis: &wire::ServerClis,
        path: Option<OsString>,
        open: OpenCall,
    ) -> io::Result<BTreeMap<String, String>> {
        let names: Vec<&String> = clis.commands.iter().filter(|n| valid_name(n)).collect();
        let project_root = PathBuf::from(&clis.project_root);
        if names.is_empty() || !project_root.is_absolute() {
            return Ok(BTreeMap::new());
        }
        // A work prepared again gets a fresh directory and socket.
        self.release(work_id);
        let dir = self.root.join(hex::encode(work_id));
        std::fs::create_dir_all(&dir)?;
        restrict(&self.root)?;
        restrict(&dir)?;
        for name in names {
            link_shim(&self.shim_exe, &dir, name)?;
        }
        let origin = Origin { work_id: work_id.to_vec(), project_root, open };
        let (socket, accept) = match listen(self.sockets.as_deref(), &dir, work_id, origin) {
            Ok(bound) => bound,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(error);
            }
        };
        let mut dirs = vec![dir.clone()];
        dirs.extend(std::env::split_paths(&path.unwrap_or_default()));
        let path = std::env::join_paths(dirs).map_err(io::Error::other)?;
        let env = BTreeMap::from([
            ("PATH".to_string(), path.to_string_lossy().into_owned()),
            (ENV_SOCKET.to_string(), socket.to_string_lossy().into_owned()),
        ]);
        self.work.lock().unwrap().insert(work_id.to_vec(), Prepared {
            dir,
            #[cfg(unix)]
            socket,
            accept,
        });
        Ok(env)
    }

    /// The work ended: its socket is closed and its shims and socket are removed.
    pub fn release(&self, work_id: &[u8]) {
        let Some(prepared) = self.work.lock().unwrap().remove(work_id) else { return };
        prepared.accept.abort();
        #[cfg(unix)]
        if let Err(error) = std::fs::remove_file(&prepared.socket) {
            tracing::debug!(socket = %prepared.socket.display(), "server CLI socket not removed: {error}");
        }
        if let Err(error) = std::fs::remove_dir_all(&prepared.dir) {
            tracing::debug!(dir = %prepared.dir.display(), "server CLI shims not removed: {error}");
        }
    }

    /// Whether `work_id` has shims and a socket now.
    pub fn is_prepared(&self, work_id: &[u8]) -> bool {
        self.work.lock().unwrap().contains_key(work_id)
    }
}

/// Binds the socket of the work whose shim directory is `dir` and serves it on the current
/// Tokio runtime: Unix, a socket of mode 0600 in the socket directory `sockets` (`None`: the
/// per-user one, SPEC `FR-D3a`), named after `dir`; Windows, a named pipe of a fresh
/// name that only the node's user may open and that refuses remote clients. Returns what `EMBER_SERVER_CLI_SOCKET` names.
#[cfg(unix)]
fn listen(
    sockets: Option<&Path>,
    dir: &Path,
    _work_id: &[u8],
    origin: Origin,
) -> io::Result<(PathBuf, tokio::task::JoinHandle<()>)> {
    use ember_platform::socket;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    let name = socket::short_name("cli", dir.as_os_str().as_bytes());
    // Not in `agent/`: only processes the node starts call it, and a sandboxed agent that could
    // reach the directory could call as another work (SPEC `FR-A11`).
    let socket = socket::socket_path_or_default(sockets, &name).map_err(io::Error::other)?;
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    let accept = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let origin = origin.clone();
                    tokio::spawn(async move {
                        let (reader, writer) = stream.into_split();
                        origin.relay_call(reader, writer).await;
                    });
                }
                Err(error) => {
                    tracing::warn!("a server CLI socket stopped: {error}");
                    return;
                }
            }
        }
    });
    Ok((socket, accept))
}

#[cfg(windows)]
fn listen(
    _sockets: Option<&Path>,
    _dir: &Path,
    work_id: &[u8],
    origin: Origin,
) -> io::Result<(PathBuf, tokio::task::JoinHandle<()>)> {
    let security = ember_platform::pipe::PipeSecurity::current_user()?;
    let name = format!(r"\\.\pipe\ember-server-cli-{}-{}", hex::encode(work_id), uuid::Uuid::new_v4().simple());
    let mut server = security.create(&name, true)?;
    let pipe = name.clone();
    let accept = tokio::spawn(async move {
        loop {
            if let Err(error) = server.connect().await {
                tracing::warn!("a server CLI pipe stopped: {error}");
                return;
            }
            let connected = server;
            server = match security.create(&pipe, false) {
                Ok(next) => next,
                Err(error) => {
                    tracing::warn!("a server CLI pipe stopped: {error}");
                    return;
                }
            };
            let origin = origin.clone();
            tokio::spawn(async move {
                let (reader, writer) = tokio::io::split(connected);
                origin.relay_call(reader, writer).await;
            });
        }
    });
    Ok((PathBuf::from(name), accept))
}

impl Origin {
    /// One shim connection on this work's socket: the call, then frames both ways until the
    /// call ends.
    pub async fn relay_call<R, W>(&self, mut shim_in: R, mut shim_out: W)
    where
        R: AsyncRead + Unpin + Send,
        W: AsyncWrite + Unpin + Send,
    {
        let Origin { work_id: origin, project_root, open } = self;
        let mut work: Work = match wire::read_frame(&mut shim_in).await {
            Ok(Some(work)) => work,
            Ok(None) => return,
            Err(error) => {
                let _ = wire::write_frame(&mut shim_out, &error.refusal()).await;
                return;
            }
        };
        let Some(wire::work::Kind::ServerCli(call)) = work.kind.as_mut() else {
            let refusal = wire::refused(RefusalCode::BadRequest, "a shim sends only a server_cli call");
            let _ = wire::write_frame(&mut shim_out, &refusal).await;
            return;
        };
        // The origin is the work of the socket the call came in on, whatever the shim said.
        call.origin = origin.clone();
        let Some(project_cwd) = relative_to(project_root, Path::new(&call.node_cwd)) else {
            let refusal = wire::refused(
                RefusalCode::ForbiddenPath,
                format!("{} runs on the server in the project folder {}; this directory is outside it", call.command, project_root.display()),
            );
            let _ = wire::write_frame(&mut shim_out, &refusal).await;
            return;
        };
        call.project_cwd = project_cwd;
        let mut work_id = Vec::with_capacity(16);
        work_id.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        work.context = Some(WorkContext { work_id, ..WorkContext::default() });
        // The node relays frames as they are, so both legs use one encoding: plain.
        work.encoding = Encoding::None as i32;

        let stream = match open().await {
            Ok(stream) => stream,
            Err(error) => {
                let refusal = wire::refused(RefusalCode::Internal, format!("the server could not be reached: {error}"));
                let _ = wire::write_frame(&mut shim_out, &refusal).await;
                return;
            }
        };
        let (mut server_out, mut server_in) = stream.into_split();
        if wire::write_frame(&mut server_out, &work).await.is_err() {
            let refusal = wire::refused(RefusalCode::Internal, "the server stream closed");
            let _ = wire::write_frame(&mut shim_out, &refusal).await;
            return;
        }
        // Shim to server frame by frame, so a shim that goes away mid-frame still ends the call
        // with a whole Cancel; server to shim as bytes until the server ends the call.
        let upstream = async {
            loop {
                match wire::read_frame::<_, Input>(&mut shim_in).await {
                    Ok(Some(input)) => {
                        if wire::write_frame(&mut server_out, &input).await.is_err() {
                            return;
                        }
                    }
                    // The shim never closes its half on purpose (closing stdin is a frame): it is
                    // gone, so the call is cancelled.
                    Ok(None) | Err(_) => {
                        let cancel = Input { kind: Some(input::Kind::Cancel(Cancel {})) };
                        let _ = wire::write_frame(&mut server_out, &cancel).await;
                        let _ = server_out.shutdown().await;
                        return;
                    }
                }
            }
        };
        let downstream = async {
            let _ = tokio::io::copy(&mut server_in, &mut shim_out).await;
            let _ = shim_out.shutdown().await;
        };
        // The call ends when the server has sent its last frame.
        tokio::select! {
            () = downstream => {}
            () = async { upstream.await; std::future::pending::<()>().await } => {}
        }
    }
}

/// `cwd` below `root` as plain names joined with `/` (empty at the root); `None` outside it.
fn relative_to(root: &Path, cwd: &Path) -> Option<String> {
    let rest = cwd.strip_prefix(root).ok()?;
    let mut names = Vec::new();
    for part in rest.components() {
        match part {
            std::path::Component::Normal(name) => names.push(name.to_str()?.to_string()),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    Some(names.join("/"))
}

/// Only the node's user may open the shim directories.
#[cfg(unix)]
fn restrict(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn link_shim(exe: &Path, dir: &Path, name: &str) -> io::Result<()> {
    let link = dir.join(name);
    match std::os::unix::fs::symlink(exe, &link) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    }
}

/// Windows finds a command by its extension, so the shim is `<name>.exe`: a hard link to the
/// shim binary, or a copy where the directory is on another volume.
#[cfg(windows)]
fn link_shim(exe: &Path, dir: &Path, name: &str) -> io::Result<()> {
    let link = dir.join(format!("{name}.exe"));
    if link.exists() {
        return Ok(());
    }
    std::fs::hard_link(exe, &link).or_else(|_| std::fs::copy(exe, &link).map(|_| ()))
}

#[cfg(all(test, unix))]
mod tests;
