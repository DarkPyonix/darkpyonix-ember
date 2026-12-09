//! The node's side of the CLIs registered on the server (SPEC `FR-X8`).
//!
//! A registered CLI is never installed or logged in on a node: it runs on ember-server. The
//! server names the registered commands in the work that starts a process
//! (`ExecStart.server_clis`, `TermCreate.server_clis`). For that work the node makes a directory
//! of shims, one per name, each a link to the `ember-server-cli` binary, and puts it in front of
//! the process's `PATH` with a socket and a token ([`ServerCliShims::prepare`]). A shim that
//! runs connects to the socket, presents the token and sends a `server_cli` call. The node
//! replaces the call's origin with the work id the token stands for, sets its directory relative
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
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The variable that names the socket a shim connects to.
pub const ENV_SOCKET: &str = "EMBER_SERVER_CLI_SOCKET";
/// The variable that holds the token a shim presents, which stands for the work it runs in.
pub const ENV_TOKEN: &str = "EMBER_SERVER_CLI_TOKEN";
/// The shim binary, installed beside `ember-node`.
pub const SHIM_BIN: &str = "ember-server-cli";
/// A token is 32 random bytes, sent as 64 lowercase hex digits.
pub const TOKEN_LEN: usize = 64;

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

/// Starts the shims of the node whose state directory is `state_dir` ([`ServerCliShims::for_node`])
/// and serves their socket on this runtime. `shim_exe` is the installed `ember-server-cli`
/// ([`shim_beside_current_exe`]). Without a state directory or that binary the node makes no
/// shims, and a registered name runs on the node as any other command; the reason is logged.
pub fn start(state_dir: Option<&Path>, socket_dir: Option<&Path>, shim_exe: Option<PathBuf>) -> Option<Arc<ServerCliShims>> {
    let Some(state_dir) = state_dir else {
        tracing::warn!("no state directory, so the CLIs registered on the server run on this node as any other command");
        return None;
    };
    let Some(shim_exe) = shim_exe else {
        tracing::warn!("{SHIM_BIN} is not installed beside this program, so the CLIs registered on the server run on this node as any other command");
        return None;
    };
    let shims = match ServerCliShims::for_node(state_dir, socket_dir, shim_exe) {
        Ok(shims) => shims,
        Err(error) => {
            tracing::warn!("the server CLI socket cannot be placed ({error}), so the CLIs registered on the server run on this node as any other command");
            return None;
        }
    };
    let serving = shims.clone();
    tokio::spawn(async move {
        if let Err(error) = serving.serve().await {
            tracing::error!("the server CLI socket stopped: {error}");
        }
    });
    Some(shims)
}

/// Whether `name` can be a shim's file name: the command names ember-server registers
/// (`[A-Za-z0-9][A-Za-z0-9._-]*`, at most 128 bytes).
fn valid_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name.len() <= 128
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

struct Prepared {
    token: String,
    dir: PathBuf,
}

/// What a token stands for: the work whose process holds it, that work's project folder, and
/// the opener of the connection the work came in on.
#[derive(Clone)]
pub struct Origin {
    pub work_id: Vec<u8>,
    pub project_root: PathBuf,
    open: OpenCall,
}

/// The shims of the work running on this node, and the socket their calls come in on.
pub struct ServerCliShims {
    /// One directory of shims per work id under this one.
    root: PathBuf,
    /// The socket (Unix) or pipe name (Windows) shims connect to.
    socket: PathBuf,
    /// The `ember-server-cli` binary each shim links to.
    shim_exe: PathBuf,
    /// Work id to its token and shim directory.
    work: Mutex<HashMap<Vec<u8>, Prepared>>,
    /// Token to what it stands for.
    tokens: Mutex<HashMap<String, Origin>>,
}

impl ServerCliShims {
    /// `root` is a directory only the node's user can open (the node's runtime directory);
    /// `socket` is where [`ServerCliShims::serve`] listens; `shim_exe` is the installed
    /// `ember-server-cli`.
    pub fn new(root: PathBuf, socket: PathBuf, shim_exe: PathBuf) -> Arc<Self> {
        Arc::new(Self { root, socket, shim_exe, work: Mutex::new(HashMap::new()), tokens: Mutex::new(HashMap::new()) })
    }

    /// The shims of the node whose state directory is `state_dir`: their directories under
    /// `<state dir>/server-cli`, and the socket in the node's socket directory (`socket_dir`, else
    /// the per-user one, SPEC `FR-D3a`) named after the state directory, so two nodes of one user
    /// do not meet; on Windows a named pipe of a fresh name.
    pub fn for_node(state_dir: &Path, socket_dir: Option<&Path>, shim_exe: PathBuf) -> io::Result<Arc<Self>> {
        #[cfg(unix)]
        let socket = {
            let name = ember_platform::socket::short_name("server-cli", state_dir.as_os_str().as_encoded_bytes());
            ember_platform::socket::socket_path_or_default(socket_dir, &name)?
        };
        #[cfg(windows)]
        let socket = {
            let _ = socket_dir;
            PathBuf::from(format!(r"\\.\pipe\ember-server-cli-{}", uuid::Uuid::new_v4().simple()))
        };
        Ok(Self::new(state_dir.join("server-cli"), socket, shim_exe))
    }

    /// The variables to add to the environment of the process that `work_id` starts, so that
    /// each command of `clis` runs on the server; its calls open their streams with `open`.
    /// `path` is the `PATH` the process would have had. No commands, or no absolute project
    /// root: no variables, and nothing on disk.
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
        let dir = self.root.join(hex::encode(work_id));
        std::fs::create_dir_all(&dir)?;
        restrict(&self.root)?;
        for name in names {
            link_shim(&self.shim_exe, &dir, name)?;
        }
        let mut bytes = [0u8; 32];
        bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
        let token = hex::encode(bytes);
        let mut dirs = vec![dir.clone()];
        dirs.extend(std::env::split_paths(&path.unwrap_or_default()));
        let path = std::env::join_paths(dirs).map_err(io::Error::other)?;
        let env = BTreeMap::from([
            ("PATH".to_string(), path.to_string_lossy().into_owned()),
            (ENV_SOCKET.to_string(), self.socket.to_string_lossy().into_owned()),
            (ENV_TOKEN.to_string(), token.clone()),
        ]);
        let prepared = Prepared { token: token.clone(), dir };
        let old = self.work.lock().unwrap().insert(work_id.to_vec(), prepared);
        let mut tokens = self.tokens.lock().unwrap();
        if let Some(old) = old {
            tokens.remove(&old.token);
        }
        tokens.insert(token, Origin { work_id: work_id.to_vec(), project_root, open });
        Ok(env)
    }

    /// The work ended: its token stops working and its shims are removed.
    pub fn release(&self, work_id: &[u8]) {
        let Some(prepared) = self.work.lock().unwrap().remove(work_id) else { return };
        self.tokens.lock().unwrap().remove(&prepared.token);
        if let Err(error) = std::fs::remove_dir_all(&prepared.dir) {
            tracing::debug!(dir = %prepared.dir.display(), "server CLI shims not removed: {error}");
        }
    }

    /// What `token` stands for, while its work runs.
    pub fn origin(&self, token: &str) -> Option<Origin> {
        self.tokens.lock().unwrap().get(token).cloned()
    }

    /// Accept shim connections until the listener fails.
    #[cfg(unix)]
    pub async fn serve(self: Arc<Self>) -> io::Result<()> {
        let _ = std::fs::remove_file(&self.socket);
        let listener = tokio::net::UnixListener::bind(&self.socket)?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.socket, std::fs::Permissions::from_mode(0o600))?;
        }
        loop {
            let (stream, _) = listener.accept().await?;
            let shims = self.clone();
            tokio::spawn(async move {
                let (reader, writer) = stream.into_split();
                shims.relay_call(reader, writer).await;
            });
        }
    }

    /// Accept shim connections until the pipe cannot be created.
    #[cfg(windows)]
    pub async fn serve(self: Arc<Self>) -> io::Result<()> {
        use tokio::net::windows::named_pipe::ServerOptions;
        let name = self.socket.as_os_str().to_owned();
        let mut server = ServerOptions::new().first_pipe_instance(true).reject_remote_clients(true).create(&name)?;
        loop {
            server.connect().await?;
            let connected = server;
            server = ServerOptions::new().reject_remote_clients(true).create(&name)?;
            let shims = self.clone();
            tokio::spawn(async move {
                let (reader, writer) = tokio::io::split(connected);
                shims.relay_call(reader, writer).await;
            });
        }
    }

    /// One shim connection: the token, the call, then frames both ways until the call ends.
    pub async fn relay_call<R, W>(&self, mut shim_in: R, mut shim_out: W)
    where
        R: AsyncRead + Unpin + Send,
        W: AsyncWrite + Unpin + Send,
    {
        let mut token = [0u8; TOKEN_LEN];
        if shim_in.read_exact(&mut token).await.is_err() {
            return;
        }
        let Some(Origin { work_id: origin, project_root, open }) = std::str::from_utf8(&token).ok().and_then(|t| self.origin(t)) else {
            let refusal = wire::refused(RefusalCode::UnknownOrigin, "this terminal's server CLI token is not valid");
            let _ = wire::write_frame(&mut shim_out, &refusal).await;
            return;
        };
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
        // The origin is the work the token was made for, whatever the shim said.
        call.origin = origin;
        let Some(project_cwd) = relative_to(&project_root, Path::new(&call.node_cwd)) else {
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

/// What the shim sends first on its connection: the token, then the call (`FR-X8`).
pub async fn shim_hello<W: AsyncWrite + Unpin>(writer: &mut W, token: &str, call: wire::ServerCliCall) -> io::Result<()> {
    if token.len() != TOKEN_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the server CLI token is malformed"));
    }
    writer.write_all(token.as_bytes()).await?;
    let work = Work { kind: Some(wire::work::Kind::ServerCli(call)), context: None, encoding: Encoding::None as i32 };
    wire::write_frame(writer, &work).await.map_err(io::Error::other)
}

/// The exit code a shim ends with for an answer that is not an exit status: 126 when access
/// refused the call, 127 when the server does not have the command, 1 otherwise (the shell's
/// conventions for "not permitted" and "not found").
pub fn refusal_exit_code(output: &Output) -> i32 {
    match &output.kind {
        Some(wire::output::Kind::Refused(refused)) => match refused.code() {
            RefusalCode::AccessDenied => 126,
            RefusalCode::NotFound => 127,
            _ => 1,
        },
        _ => 1,
    }
}

pub mod shim;

#[cfg(all(test, unix))]
mod tests;
