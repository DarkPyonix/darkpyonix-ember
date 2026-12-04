//! A loopback port on this machine that reaches a node's DarkPyonix manager (SPEC `FR-X12`).
//!
//! Each TCP connection accepted on the port is carried over one new `ManagerOpen` tunnel to the
//! node, which joins it to its manager. Bytes pass unchanged both ways: the caller authenticates
//! to the manager with the manager's own token.

use std::net::SocketAddr;

use tokio::net::{TcpListener, TcpStream};

use super::WorkClient;

/// A listening loopback port that forwards to one node's manager. Dropping it stops accepting;
/// connections already forwarded run until either side closes.
pub struct ManagerForward {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl ManagerForward {
    /// Listens on `127.0.0.1:port` (`0` picks a free port) and forwards to `node`'s manager.
    pub async fn bind(node: WorkClient, port: u16) -> std::io::Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(accept(listener, node));
        Ok(Self { addr, task })
    }

    /// The loopback address a CLI, IDE or agent on this machine uses as the manager's.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for ManagerForward {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn accept(listener: TcpListener, node: WorkClient) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                tracing::debug!("manager forward accept failed: {error}");
                continue;
            }
        };
        tokio::spawn(forward(stream, node.clone()));
    }
}

/// Carries one accepted connection. A refused tunnel closes the connection: the caller sees
/// the manager as unreachable, as it would a local manager that is not running.
async fn forward(stream: TcpStream, node: WorkClient) {
    let _ = stream.set_nodelay(true);
    match node.open_manager().await {
        Ok(pipe) => {
            if let Err(error) = pipe.bridge(stream).await {
                tracing::debug!("manager tunnel ended: {error}");
            }
        }
        Err(error) => tracing::debug!("manager tunnel refused: {error}"),
    }
}
