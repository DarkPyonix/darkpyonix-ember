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
//! anything more. A matching connection becomes one stream to the granted node's `ember-work`
//! service over the server's transport, and the bridge relays the frames both ways unchanged.
//!
//! ```text
//! ember-exec ──socket: secret, then work frames──▶ bridge ──transport stream (ember-work)──▶ node
//! ```
//!
//! No node URL and no node token reach the shim.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use ember_network::transport::{Dialer, PeerAddr, PeerId};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

/// The length of a secret: 32 random bytes as lowercase hex.
pub const SECRET_LEN: usize = 64;

/// How long a connection has to send its secret.
pub const SECRET_TIMEOUT: Duration = Duration::from_secs(5);

/// Secrets handed out, each with the node its connections reach.
type Grants = Arc<Mutex<HashMap<String, PeerAddr>>>;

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
    /// it forwards through `dialer`. Callable from synchronous code inside a Tokio runtime (the
    /// session start hook).
    pub fn start(dialer: Dialer, runtime_dir: &Path) -> anyhow::Result<ExecBridge> {
        let handle = tokio::runtime::Handle::try_current().context("the exec bridge needs a Tokio runtime")?;
        let grants: Grants = Arc::default();
        Self::bind(handle, dialer, runtime_dir, grants)
    }

    #[cfg(unix)]
    fn bind(handle: tokio::runtime::Handle, dialer: Dialer, runtime_dir: &Path, grants: Grants) -> anyhow::Result<ExecBridge> {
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
                            tokio::spawn(serve_conn(conn, grants.clone(), dialer.clone()));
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

    #[cfg(windows)]
    fn bind(handle: tokio::runtime::Handle, dialer: Dialer, _runtime_dir: &Path, grants: Grants) -> anyhow::Result<ExecBridge> {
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
                            tokio::spawn(serve_conn(this, grants.clone(), dialer.clone()));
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

    /// A fresh secret whose connections reach `peer`, for one agent launch.
    pub fn grant(&self, peer: PeerAddr) -> String {
        let secret = random_hex(SECRET_LEN / 2);
        self.grants.lock().unwrap().insert(secret.clone(), peer);
        secret
    }

    /// Voids every secret that reaches `peer` (the computer was removed).
    pub fn revoke_peer(&self, peer: &PeerId) {
        self.grants.lock().unwrap().retain(|_, addr| addr.peer != *peer);
    }
}

/// The node `presented` was granted for, compared with every secret in constant time.
fn granted(grants: &Grants, presented: &[u8]) -> Option<PeerAddr> {
    let grants = grants.lock().unwrap();
    let mut found = None;
    for (secret, addr) in grants.iter() {
        if same_secret(secret.as_bytes(), presented) {
            found = Some(addr.clone());
        }
    }
    found
}

/// One shim connection: the secret, then a relay to the node's work service.
async fn serve_conn<S>(mut conn: S, grants: Grants, dialer: Dialer)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut presented = [0u8; SECRET_LEN];
    match tokio::time::timeout(SECRET_TIMEOUT, conn.read_exact(&mut presented)).await {
        Ok(Ok(_)) => {}
        _ => return,
    }
    // A wrong secret closes the connection here: no frame is read.
    let Some(peer) = granted(&grants, &presented) else {
        tracing::debug!("exec bridge: a connection with a wrong secret was closed");
        return;
    };
    let mut stream = match dialer.open_bi(&peer, ember_network::work::SERVICE).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(peer = %peer.peer.fmt_short(), "exec bridge: {e}");
            return;
        }
    };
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
}
