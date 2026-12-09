//! The `ember-exec` shim's channel to nodes (SPEC `FR-X9i`, Claude Code path of `FR-X1`).
//!
//! The shim runs as its own process per Bash call and has no transport identity (and must not:
//! a node admits only the server's peer id, `FR-N3`, `FR-X9h`). It speaks work frames
//! (`ember_network::work`) to this bridge instead, on a socket only the server's user can open:
//! a Unix domain socket with mode 0600 in a 0700 folder of the runtime dir, or a named pipe whose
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

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use ember_network::transport::{Dialer, PeerAddr, PeerId};
use ember_network::work::{self as wire, ProcessEnd, ProcessWork};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::api::tools::server_cli::ServerClis;

/// The server CLIs the execs the bridge relays are offered, when this server serves them.
type Offers = Option<Arc<ServerClis>>;

/// The length of a secret: 32 random bytes as lowercase hex.
pub const SECRET_LEN: usize = 64;

/// How long a connection has to send its secret.
pub const SECRET_TIMEOUT: Duration = Duration::from_secs(5);

/// A secret handed out: the node its connections reach (its computer id and peer), and the
/// session whose launch holds it.
#[derive(Clone, Debug)]
struct Grant {
    computer: String,
    peer: PeerAddr,
    session: String,
}

/// Secrets handed out, by secret.
type Grants = Arc<Mutex<HashMap<String, Grant>>>;

/// Records `secret` for `session`'s launch on computer `computer` at `peer`, voiding any earlier
/// secret of that session.
fn put_grant(grants: &Grants, session: &str, computer: &str, peer: PeerAddr, secret: String) {
    let mut g = grants.lock().unwrap();
    g.retain(|_, grant| grant.session != session);
    g.insert(secret, Grant { computer: computer.to_string(), peer, session: session.to_string() });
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
    /// Binds the bridge's socket under `runtime_dir` and starts accepting shim connections, which
    /// it forwards through `dialer`, offering their execs to `offers`. Callable from synchronous
    /// code inside a Tokio runtime (the session start hook).
    pub fn start(dialer: Dialer, runtime_dir: &Path, offers: Offers) -> anyhow::Result<ExecBridge> {
        let handle = tokio::runtime::Handle::try_current().context("the exec bridge needs a Tokio runtime")?;
        let grants: Grants = Arc::default();
        Self::bind(handle, dialer, runtime_dir, grants, offers)
    }

    #[cfg(unix)]
    fn bind(
        handle: tokio::runtime::Handle,
        dialer: Dialer,
        runtime_dir: &Path,
        grants: Grants,
        offers: Offers,
    ) -> anyhow::Result<ExecBridge> {
        use std::os::unix::fs::PermissionsExt;
        // A folder only this user can enter, so the socket is never reachable, even before its
        // own mode is set.
        let dir = runtime_dir.join("exec");
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let socket = dir.join(format!("bridge-{}.sock", random_hex(4)));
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
                            tokio::spawn(serve_conn(conn, grants.clone(), dialer.clone(), offers.clone()));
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
        _dialer: Dialer,
        _runtime_dir: &Path,
        _grants: Grants,
        _offers: Offers,
    ) -> anyhow::Result<ExecBridge> {
        anyhow::bail!("the exec bridge needs a Unix domain socket or a Windows named pipe, and this platform has neither")
    }

    #[cfg(windows)]
    fn bind(
        handle: tokio::runtime::Handle,
        dialer: Dialer,
        _runtime_dir: &Path,
        grants: Grants,
        offers: Offers,
    ) -> anyhow::Result<ExecBridge> {
        use crate::owner::door::pipe::PipeSecurity;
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
                            tokio::spawn(serve_conn(this, grants.clone(), dialer.clone(), offers.clone()));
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

    /// A fresh secret whose connections reach computer `computer` at `peer`, for one agent launch
    /// of `session`. The session's earlier secret, if any, is void from now on (its launch has
    /// ended).
    pub fn grant(&self, session: &str, computer: &str, peer: PeerAddr) -> String {
        let secret = random_hex(SECRET_LEN / 2);
        put_grant(&self.grants, session, computer, peer, secret.clone());
        secret
    }

    /// Voids the secret of `session`'s launch (its agent was released, for example by a switch).
    pub fn revoke_session(&self, session: &str) {
        drop_session(&self.grants, session);
    }

    /// Voids every secret that reaches `peer` (the computer was removed).
    pub fn revoke_peer(&self, peer: &PeerId) {
        self.grants.lock().unwrap().retain(|_, grant| grant.peer.peer != *peer);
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
    let (Some(clis), Some(wire::work::Kind::Exec(start))) = (offers, work.kind.as_mut()) else {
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

/// One shim connection: the secret, the `Work` (offered the server CLIs), then a relay to the
/// node's work service.
async fn serve_conn<S>(mut conn: S, grants: Grants, dialer: Dialer, offers: Offers)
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
    let peer = grant.peer;
    let mut stream = match dialer.open_bi(&peer, ember_network::work::SERVICE).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(peer = %peer.peer.fmt_short(), "exec bridge: {e}");
            return;
        }
    };
    let sent = async {
        wire::write_frame(&mut stream, &work).await.map_err(std::io::Error::other)?;
        stream.flush().await
    };
    if let Err(e) = sent.await {
        tracing::debug!("exec bridge: the work could not be sent: {e}");
        return;
    }
    if let Err(e) = tokio::io::copy_bidirectional(&mut conn, &mut stream).await {
        tracing::debug!("exec bridge connection ended: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        put_grant(&grants, "s1", "pi", node.clone(), first.clone());
        put_grant(&grants, "s2", "pi", node.clone(), other.clone());
        assert_eq!(granted(&grants, first.as_bytes()).map(|g| (g.peer.peer, g.computer)), Some((node.peer, "pi".to_string())));
        // The next launch of s1: its first secret no longer opens anything; s2 keeps its own.
        put_grant(&grants, "s1", "pi", node.clone(), second.clone());
        assert!(granted(&grants, first.as_bytes()).is_none());
        assert!(granted(&grants, second.as_bytes()).is_some());
        assert!(granted(&grants, other.as_bytes()).is_some());
        assert_eq!(grants.lock().unwrap().len(), 2, "one live secret per session");
        // A switch releases s1's agent: its secret goes, s2's stays.
        drop_session(&grants, "s1");
        assert!(granted(&grants, second.as_bytes()).is_none());
        assert!(granted(&grants, other.as_bytes()).is_some());
    }
}
