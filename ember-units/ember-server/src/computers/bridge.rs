//! The `ember-exec` shim's channel to nodes (SPEC `FR-X9i`, Claude Code path of `FR-X1`).
//!
//! The shim runs as its own process per Bash call and has no transport identity (and must not:
//! a node admits only the server's peer id, `FR-N3`, `FR-X9h`). It speaks work frames
//! (`ember_network::work`) to this bridge instead, on a socket only the server's user can open:
//! a Unix domain socket with mode 0600 in the agents' part of the socket directory (`FR-D3a`), or a named pipe whose
//! security descriptor lists only the server's user on Windows. Every connection first sends a
//! secret; the bridge reads exactly that many bytes, compares them with the secrets it handed out
//! ([`ExecBridge::grant`], one per agent launch, passed in the shim's environment after the agent
//! environment is scrubbed, `FR-A11`), and closes the connection on a mismatch before reading
//! anything more.
//!
//! A secret lives as long as the agent launch it was made for: each session holds at most one,
//! the next launch of that session voids the previous one, and so does a switch of the session's
//! computer ([`ExecBridge::revoke_session`]) or the removal of the computer
//! ([`ExecBridge::revoke_peer`]). The server does not see each shim call end (the shim is a child
//! of the agent), so a launch, not a call, is the unit; the number of live secrets is bounded by
//! the number of sessions. A matching connection becomes one stream to the granted node's `ember-work`
//! service over the server's transport, and the bridge relays the frames both ways.
//!
//! ```text
//! ember-exec ──socket: secret, then work frames──▶ bridge ──transport stream (ember-work)──▶ node
//! ```
//!
//! No node URL and no node token reach the shim.
//!
//! The bridge reads the first frame, the `Work`, itself: an exec is offered to the CLIs
//! registered on the server for the session the secret was granted to, and goes on with the `server_clis`
//! they answer; its origin is forgotten when the relay ends. Every other frame passes unchanged.
//! An exec is also recorded as a run of that session (SPEC FR-L18.11): the node's frames are
//! read whole, sent on to the shim unchanged and first, and their output and exit copied into
//! the run, with the shim's cwd marker taken out of stderr as the shim does.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use ember_network::transport::{PeerAddr, PeerId};
use ember_network::Network;
use ember_network::work::client::WorkClient;
use ember_network::work::{self as wire, ProcessEnd, ProcessWork};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::api::tools::server_cli::ServerClis;
#[cfg(unix)]
use crate::computers::mount::AGENT_SOCKETS;

/// What the bridge adds to the execs it relays: the server CLIs they are offered, when this
/// server serves them, and the run record they are written to (FR-L18.11).
#[derive(Clone, Default)]
struct Offers {
    clis: Option<Arc<ServerClis>>,
    runs: Option<Arc<crate::runs::Runs>>,
}

/// The length of a secret: 32 random bytes as lowercase hex.
pub const SECRET_LEN: usize = 64;

/// How long a connection has to send its secret.
pub const SECRET_TIMEOUT: Duration = Duration::from_secs(5);

/// The node a grant's connections reach.
#[derive(Clone, Debug)]
pub enum BridgeTarget {
    /// A registered computer's node, over the server's transport.
    Peer(PeerAddr),
    /// The node composed into this server, in memory (`FR-W4`; SPEC FR-L18.11: a session on this
    /// server's computer runs its shell tool through the shim too).
    Local(WorkClient),
}

/// A secret handed out: the node its connections reach (its computer id and target), and the
/// session whose launch holds it.
#[derive(Clone, Debug)]
struct Grant {
    computer: String,
    target: BridgeTarget,
    session: String,
}

/// Secrets handed out, by secret.
type Grants = Arc<Mutex<HashMap<String, Grant>>>;

/// Records `secret` for `session`'s launch on computer `computer` at `target`, voiding any
/// earlier secret of that session.
fn put_grant(grants: &Grants, session: &str, computer: &str, target: BridgeTarget, secret: String) {
    let mut g = grants.lock().unwrap();
    g.retain(|_, grant| grant.session != session);
    g.insert(secret, Grant { computer: computer.to_string(), target, session: session.to_string() });
}

/// Voids `session`'s secret.
fn drop_session(grants: &Grants, session: &str) {
    grants.lock().unwrap().retain(|_, grant| grant.session != session);
}

/// The running bridge. Dropping it stops accepting connections (and removes the socket file).
pub struct ExecBridge {
    address: String,
    grants: Grants,
    task: tokio::task::JoinHandle<()>,
    #[cfg(unix)]
    socket: std::path::PathBuf,
}

impl Drop for ExecBridge {
    fn drop(&mut self) {
        self.task.abort();
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).expect("the OS random source");
    hex_string(&buf)
}

fn hex_string(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Equal without an early exit, so the time taken says nothing about how much matched.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl ExecBridge {
    /// Binds the bridge's socket and starts accepting shim connections, which it forwards
    /// through `network`, offering their execs to `offers`. Callable from synchronous
    /// code inside a Tokio runtime (the session start hook). On Unix the socket is
    /// `agent/bridge-<8 hex>.sock` in the per-user socket directory, or in `sockets` when given
    /// (tests give their own).
    pub fn start(
        network: Option<Network>,
        sockets: Option<&Path>,
        clis: Option<Arc<ServerClis>>,
        runs: Option<Arc<crate::runs::Runs>>,
    ) -> anyhow::Result<ExecBridge> {
        let handle = tokio::runtime::Handle::try_current().context("the exec bridge needs a Tokio runtime")?;
        let grants: Grants = Arc::default();
        let offers = Offers { clis, runs };
        Self::bind(handle, network, sockets, grants, offers)
    }

    #[cfg(unix)]
    fn bind(
        handle: tokio::runtime::Handle,
        network: Option<Network>,
        sockets: Option<&Path>,
        grants: Grants,
        offers: Offers,
    ) -> anyhow::Result<ExecBridge> {
        use std::os::unix::fs::PermissionsExt;
        // The folder is one only this user can enter, so the socket is never reachable, even
        // before its own mode is set.
        let name = format!("bridge-{}.sock", random_hex(4));
        let socket = match sockets {
            Some(dir) => ember_platform::socket::socket_path_under_in(dir, AGENT_SOCKETS, &name)?,
            None => ember_platform::socket::socket_path_under(AGENT_SOCKETS, &name)?,
        };
        let listener = {
            let _guard = handle.enter();
            tokio::net::UnixListener::bind(&socket).with_context(|| format!("binding {}", socket.display()))?
        };
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        let task = {
            let grants = grants.clone();
            handle.spawn(async move {
                loop {
                    match listener.accept().await {
                        Ok((conn, _)) => {
                            tokio::spawn(serve_conn(conn, grants.clone(), network.clone(), offers.clone()));
                        }
                        Err(e) => {
                            tracing::warn!("exec bridge accept failed: {e}");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
            })
        };
        Ok(ExecBridge { address: socket.to_string_lossy().into_owned(), grants, task, socket })
    }

    #[cfg(not(any(unix, windows)))]
    fn bind(
        _handle: tokio::runtime::Handle,
        _network: Option<Network>,
        _sockets: Option<&Path>,
        _grants: Grants,
        _offers: Offers,
    ) -> anyhow::Result<ExecBridge> {
        anyhow::bail!("the exec bridge needs a Unix domain socket or a Windows named pipe, and this platform has neither")
    }

    #[cfg(windows)]
    fn bind(
        handle: tokio::runtime::Handle,
        network: Option<Network>,
        _sockets: Option<&Path>,
        grants: Grants,
        offers: Offers,
    ) -> anyhow::Result<ExecBridge> {
        use ember_platform::pipe::PipeSecurity;
        let name = format!(r"\\.\pipe\ember-exec-{}", random_hex(8));
        let security = Arc::new(PipeSecurity::current_user()?);
        let first = {
            let _guard = handle.enter();
            security.create(&name, true)?
        };
        let task = {
            let grants = grants.clone();
            let name = name.clone();
            handle.spawn(async move {
                let mut server = first;
                loop {
                    let connected = server.connect().await;
                    // The next instance listens before this one is handed on.
                    let next = loop {
                        match security.create(&name, false) {
                            Ok(s) => break s,
                            Err(e) => {
                                tracing::warn!("exec bridge: cannot create a pipe instance: {e}");
                                tokio::time::sleep(Duration::from_millis(200)).await;
                            }
                        }
                    };
                    let this = std::mem::replace(&mut server, next);
                    match connected {
                        Ok(()) => {
                            tokio::spawn(serve_conn(this, grants.clone(), network.clone(), offers.clone()));
                        }
                        Err(e) => tracing::warn!("exec bridge: pipe connect failed: {e}"),
                    }
                }
            })
        };
        Ok(ExecBridge { address: name, grants, task })
    }

    /// The socket path (Unix) or pipe name (Windows) the shim connects to.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// A fresh secret whose connections reach computer `computer` at `target`, for one agent
    /// launch of `session`. The session's earlier secret, if any, is void from now on (its launch
    /// has ended).
    pub fn grant(&self, session: &str, computer: &str, target: BridgeTarget) -> String {
        let secret = random_hex(SECRET_LEN / 2);
        put_grant(&self.grants, session, computer, target, secret.clone());
        secret
    }

    /// Voids the secret of `session`'s launch (its agent was released, for example by a switch).
    pub fn revoke_session(&self, session: &str) {
        drop_session(&self.grants, session);
    }

    /// Voids every secret that reaches `peer` (the computer was removed).
    pub fn revoke_peer(&self, peer: &PeerId) {
        self.grants
            .lock()
            .unwrap()
            .retain(|_, grant| !matches!(&grant.target, BridgeTarget::Peer(addr) if addr.peer == *peer));
    }
}

/// The grant `presented` matches, compared with every secret in constant time.
fn granted(grants: &Grants, presented: &[u8]) -> Option<Grant> {
    let grants = grants.lock().unwrap();
    let mut found = None;
    for (secret, grant) in grants.iter() {
        if same_secret(secret.as_bytes(), presented) {
            found = Some(grant.clone());
        }
    }
    found
}

/// `work` as the bridge sends it on: an exec offered to `offers` for `grant`'s session, with the
/// `server_clis` they answer, and what forgets its origin when the relay ends.
fn offer(work: &mut wire::Work, grant: &Grant, offers: &Offers) -> ProcessEnd {
    let (Some(clis), Some(wire::work::Kind::Exec(start))) = (&offers.clis, work.kind.as_mut()) else {
        return ProcessEnd::none();
    };
    let work_id = work.context.as_ref().map(|context| context.work_id.clone()).unwrap_or_default();
    if work_id.is_empty() {
        // A call names its origin by work id, so work without one gets no CLIs.
        start.server_clis = None;
        return ProcessEnd::none();
    }
    let hook = clis.hook(&grant.computer);
    start.server_clis = hook.offer(&ProcessWork { work_id: &work_id, session: &grant.session, project: None, cwd: "" });
    ProcessEnd::new(hook, work_id)
}

/// A byte stream to a node's work service: a transport stream, or the in-memory one of the
/// node composed into this server.
trait NodeIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> NodeIo for T {}

/// Opens a stream to `target`'s work service.
async fn open_node(target: &BridgeTarget, network: Option<&Network>) -> Option<Box<dyn NodeIo>> {
    match target {
        BridgeTarget::Peer(peer) => {
            let Some(network) = network else {
                tracing::warn!(peer = %peer.peer.fmt_short(), "exec bridge: this server has no transport");
                return None;
            };
            match network.open(peer, ember_network::work::SERVICE).await {
                Ok(stream) => Some(Box::new(stream)),
                Err(e) => {
                    tracing::warn!(peer = %peer.peer.fmt_short(), "exec bridge: {e}");
                    None
                }
            }
        }
        BridgeTarget::Local(work) => match work.in_process_stream() {
            Some(stream) => Some(Box::new(stream)),
            None => {
                tracing::warn!("exec bridge: the local node is not in this process");
                None
            }
        },
    }
}

/// One shim connection: the secret, the `Work` (offered the server CLIs), then a relay to the
/// node's work service, which ends when either side closes. The node's frames are read whole
/// and sent on unchanged; an exec's are also copied into its run (FR-L18.11).
async fn serve_conn<S>(mut conn: S, grants: Grants, network: Option<Network>, offers: Offers)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut presented = [0u8; SECRET_LEN];
    match tokio::time::timeout(SECRET_TIMEOUT, conn.read_exact(&mut presented)).await {
        Ok(Ok(_)) => {}
        _ => return,
    }
    // A wrong secret closes the connection here: no frame is read.
    let Some(grant) = granted(&grants, &presented) else {
        tracing::debug!("exec bridge: a connection with a wrong secret was closed");
        return;
    };
    // The Work frame is always plain protobuf, so it is read and sent again as it is,
    // with the server CLIs of an exec filled in.
    let mut work: wire::Work = match wire::read_frame(&mut conn).await {
        Ok(Some(work)) => work,
        Ok(None) => return,
        Err(e) => {
            tracing::debug!("exec bridge: the first frame did not read: {e}");
            return;
        }
    };
    let _ending = offer(&mut work, &grant, &offers);
    let mut record = ExecRecord::start(&work, &grant, &offers);
    let Some(mut stream) = open_node(&grant.target, network.as_ref()).await else { return };
    let sent = async {
        wire::write_frame(&mut stream, &work).await.map_err(std::io::Error::other)?;
        stream.flush().await
    };
    if let Err(e) = sent.await {
        tracing::debug!("exec bridge: the work could not be sent: {e}");
        return;
    }
    let (mut conn_r, mut conn_w) = tokio::io::split(conn);
    let (stream_r, mut stream_w) = tokio::io::split(stream);
    let up = async {
        let _ = tokio::io::copy(&mut conn_r, &mut stream_w).await;
        let _ = stream_w.shutdown().await;
    };
    let down = async {
        let mut stream_r = tokio::io::BufReader::new(stream_r);
        loop {
            let frame = match read_raw_frame(&mut stream_r).await {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(e) => {
                    tracing::debug!("exec bridge: a node frame did not read: {e}");
                    break;
                }
            };
            // The shim first; the record never delays it.
            if conn_w.write_all(&frame).await.is_err() || conn_w.flush().await.is_err() {
                break;
            }
            if let Some(record) = record.as_mut() {
                record.frame(&frame).await;
            }
        }
        let _ = conn_w.shutdown().await;
    };
    // The shim's half-close (its inputs ended, for example a dropped stdin) is passed on and the
    // node's frames still come back until the exit; the node's side ending ends the relay.
    {
        tokio::pin!(up, down);
        tokio::select! {
            _ = &mut down => {}
            _ = &mut up => down.await,
        }
    }
    if let Some(record) = record {
        record.end();
    }
}

/// One whole frame as it came (its length prefix and body), or `None` at a clean end.
async fn read_raw_frame<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let mut frame = Vec::new();
    let mut length: u64 = 0;
    let mut shift = 0;
    loop {
        let mut byte = [0u8; 1];
        if reader.read(&mut byte).await? == 0 {
            return if frame.is_empty() { Ok(None) } else { Err(std::io::ErrorKind::UnexpectedEof.into()) };
        }
        frame.push(byte[0]);
        length |= u64::from(byte[0] & 0x7f) << shift;
        if byte[0] & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift >= 64 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "a frame length too long"));
        }
    }
    if length > wire::MAX_FRAME as u64 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "a frame too large"));
    }
    let head = frame.len();
    frame.resize(head + length as usize, 0);
    reader.read_exact(&mut frame[head..]).await?;
    Ok(Some(frame))
}

/// The run an exec relayed by the bridge is recorded as (FR-L18.11).
struct ExecRecord {
    run: crate::runs::RunWriter,
    reader: wire::FrameReader,
    /// Takes the shim's cwd marker out of stderr; `None` once the stream ended.
    stderr: Option<super::shim::MarkerFilter>,
}

/// The command a run records for an exec: for the shim's `<shell> -l -c <string>`, the command the
/// agent asked for ([`super::shim::user_command`]); otherwise the argv as sent.
fn run_command(program: Option<&wire::exec_start::Program>) -> Vec<String> {
    match program {
        Some(wire::exec_start::Program::Argv(argv)) => match argv.args.as_slice() {
            [_, l, c, string] if l == "-l" && c == "-c" => match super::shim::user_command(string) {
                Some(command) => vec![command],
                None => argv.args.clone(),
            },
            _ => argv.args.clone(),
        },
        Some(wire::exec_start::Program::Shell(shell)) => vec![shell.clone()],
        None => Vec::new(),
    }
}

impl ExecRecord {
    /// The run of `work` for `grant`'s session, when it is an exec and runs are recorded.
    fn start(work: &wire::Work, grant: &Grant, offers: &Offers) -> Option<ExecRecord> {
        let runs = offers.runs.as_ref()?;
        let kind = work.kind.as_ref()?;
        let wire::work::Kind::Exec(start) = kind else { return None };
        let compression = wire::compression(work, kind).ok()?;
        let reader = wire::FrameReader::new(compression).ok()?;
        let run = runs.recorder(&grant.session).start(run_command(start.program.as_ref()), &start.cwd);
        Some(ExecRecord { run, reader, stderr: Some(super::shim::MarkerFilter::default()) })
    }

    /// Copies the output and exit of one node frame (`frame` as it came) into the run.
    async fn frame(&mut self, frame: &[u8]) {
        let mut bytes = frame;
        let output: wire::Output = match self.reader.read(&mut bytes).await {
            Ok(Some(output)) => output,
            _ => return,
        };
        let Some(wire::output::Kind::Exec(wire::ExecEvent { kind: Some(kind) })) = output.kind else { return };
        match kind {
            wire::exec_event::Kind::Stdout(out) => self.run.output(&out.data),
            wire::exec_event::Kind::Stderr(out) => {
                if let Some(filter) = self.stderr.as_mut() {
                    let shown = filter.feed(&out.data);
                    self.run.output(&shown);
                }
            }
            wire::exec_event::Kind::Exit(status) => {
                self.flush_stderr();
                self.run.exit(status.code, status.signal);
            }
            _ => {}
        }
    }

    /// Bytes the marker filter held back as a possible marker start are output after all.
    fn flush_stderr(&mut self) {
        if let Some(filter) = self.stderr.take() {
            let (held, _cwd) = filter.finish();
            self.run.output(&held);
        }
    }

    /// The relay ended: what is held back is output; a run with no exit ends without a code.
    fn end(mut self) {
        self.flush_stderr();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bridge's socket is in the agents' part of the socket directory, fits `sun_path`, is
    /// private, and goes when the bridge is dropped (SPEC FR-D3a, #1550).
    #[cfg(unix)]
    #[tokio::test]
    async fn fr_d3a_bridge_socket_lives_in_the_socket_dir() {
        use std::os::unix::fs::PermissionsExt;
        let sockets = ember_platform::test_support::ScratchSocketDir::new();
        let bridge = ExecBridge::start(None, Some(sockets.path()), None, None).unwrap();
        let path = std::path::PathBuf::from(bridge.address());
        assert_eq!(path.parent(), Some(sockets.path().join(AGENT_SOCKETS).as_path()));
        assert!(path.as_os_str().len() <= ember_platform::socket::max_path_len(), "{}", path.display());
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        drop(bridge);
        assert!(!path.exists(), "dropping the bridge removes its socket");
    }

    /// A socket directory over the limit is refused with the path and the limit (SPEC FR-D3a).
    #[cfg(unix)]
    #[tokio::test]
    async fn fr_d3a_bridge_in_an_over_long_socket_dir_names_the_limit() {
        let max = ember_platform::socket::max_path_len();
        let long = std::path::PathBuf::from(format!("/{}", "s".repeat(max)));
        let error = match ExecBridge::start(None, Some(&long), None, None) {
            Ok(_) => panic!("an over-long socket path cannot be bound"),
            Err(e) => format!("{e:#}"),
        };
        assert!(error.contains(&format!("limit of {max} bytes")), "{error}");
        assert!(!long.exists());
    }

    #[test]
    fn fr_x9i_secrets_compare_whole() {
        assert!(same_secret(b"abcd", b"abcd"));
        assert!(!same_secret(b"abcd", b"abce"));
        assert!(!same_secret(b"abcd", b"abc"));
        assert_eq!(random_hex(SECRET_LEN / 2).len(), SECRET_LEN);
    }

    #[test]
    fn fr_x9i_a_new_launch_voids_the_sessions_earlier_secret() {
        let grants: Grants = Arc::default();
        let node = PeerAddr::new(ember_network::transport::SecretKey::generate().peer_id());
        let (first, second, other) = (random_hex(32), random_hex(32), random_hex(32));
        put_grant(&grants, "s1", "pi", BridgeTarget::Peer(node.clone()), first.clone());
        put_grant(&grants, "s2", "pi", BridgeTarget::Peer(node.clone()), other.clone());
        let found = granted(&grants, first.as_bytes()).map(|g| match g.target {
            BridgeTarget::Peer(addr) => (addr.peer, g.computer),
            BridgeTarget::Local(_) => panic!("a peer grant"),
        });
        assert_eq!(found, Some((node.peer, "pi".to_string())));
        // The next launch of s1: its first secret no longer opens anything; s2 keeps its own.
        put_grant(&grants, "s1", "pi", BridgeTarget::Peer(node.clone()), second.clone());
        assert!(granted(&grants, first.as_bytes()).is_none());
        assert!(granted(&grants, second.as_bytes()).is_some());
        assert!(granted(&grants, other.as_bytes()).is_some());
        assert_eq!(grants.lock().unwrap().len(), 2, "one live secret per session");
        // A switch releases s1's agent: its secret goes, s2's stays.
        drop_session(&grants, "s1");
        assert!(granted(&grants, second.as_bytes()).is_none());
        assert!(granted(&grants, other.as_bytes()).is_some());
    }

    async fn frame_of(kind: wire::exec_event::Kind) -> Vec<u8> {
        let output = wire::Output { kind: Some(wire::output::Kind::Exec(wire::ExecEvent { kind: Some(kind) })) };
        let mut frame = Vec::new();
        wire::write_frame(&mut frame, &output).await.unwrap();
        frame
    }

    /// FR-L18.11: an exec the bridge relays is one run of the grant's session, with its output
    /// (the shim's cwd marker taken out of stderr) and its exit; other work is not recorded.
    #[tokio::test]
    async fn fr_l18_11_the_bridge_records_a_shim_exec_as_a_run() {
        let runs = crate::runs::Runs::open_in_memory().unwrap();
        let offers = Offers { clis: None, runs: Some(runs.clone()) };
        let node = PeerAddr::new(ember_network::transport::SecretKey::generate().peer_id());
        let grant = Grant { computer: "pi".into(), target: BridgeTarget::Peer(node), session: "s1".into() };
        let string = super::super::shim::remote_command("source s || true && eval 'ls -a'");
        let start = wire::ExecStart {
            program: Some(wire::exec_start::Program::Argv(wire::Argv { args: vec!["bash".into(), "-l".into(), "-c".into(), string] })),
            cwd: "/w".into(),
            ..Default::default()
        };
        let work = wire::Work { kind: Some(wire::work::Kind::Exec(start)), ..Default::default() };
        let mut record = ExecRecord::start(&work, &grant, &offers).expect("an exec is recorded");
        let other = wire::Work { kind: Some(wire::work::Kind::TermList(Default::default())), ..Default::default() };
        assert!(ExecRecord::start(&other, &grant, &offers).is_none(), "only an exec is a run");

        for kind in [
            wire::exec_event::Kind::Started(7),
            wire::exec_event::Kind::Stdout(wire::ExecOutput { data: b"a.txt\n".to_vec(), ..Default::default() }),
            wire::exec_event::Kind::Stderr(wire::ExecOutput { data: b"warn\n\x1eEMBER_CWD:/w\x1e\n".to_vec(), ..Default::default() }),
            // A marker start that never completes is output, not dropped.
            wire::exec_event::Kind::Stderr(wire::ExecOutput { data: b"\x1eEMB".to_vec(), ..Default::default() }),
            wire::exec_event::Kind::Exit(wire::ExitStatus { code: Some(0), signal: None }),
        ] {
            record.frame(&frame_of(kind).await).await;
        }
        let list = runs.list("s1").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].command, vec!["ls -a"], "the agent's command, not the shim's wrapper");
        assert_eq!((list[0].cwd.as_str(), list[0].exit_code), ("/w", Some(0)));
        assert_eq!(list[0].state, crate::runs::RunState::Exited);
        // The output is checked through the read route in `tests/fr_l18_11_runs.rs`; here, that
        // the marker never reached it.
        let stored = runs.output_for_test(&list[0].id);
        assert_eq!(stored, b"a.txt\nwarn\n\x1eEMB".to_vec());
    }
}
