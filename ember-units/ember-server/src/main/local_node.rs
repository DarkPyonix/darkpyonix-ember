//! This machine's node, composed into the server binary (SPEC FR-D1 process structure, the one
//! exception; FR-W4, #455). The server reaches it only through [`LocalComputer`]: its work in
//! memory ([`WorkClient::in_process`]): exec, terminals and files go there. For the route groups
//! not yet on the work wire it serves its node API behind a loopback listener. This starts ONE
//! node for the server's own machine on `127.0.0.1:0`, the first time the local computer is used
//! (a server that never uses it binds nothing). Dropping the value aborts the accept task and
//! closes the port.
//!
//! Security: the listener is loopback only. Its Bearer token is 32 bytes from the OS random source
//! (`getrandom`, 256 bits, 64 hex characters), held in memory only and never logged or written. The
//! client ignores proxy variables ([`NodeClient::new_local`]), so the token never goes to a proxy
//! named in the server's environment. Another OS user on the machine can connect to the port but
//! cannot authenticate. The node serves file and terminal operations as the server user within its
//! roots (`$HOME`), so the token equals the server token in power. It is reachable only through the
//! relay routes, which stay behind `auth::protect`.
//!
//! Terminals (FR-P9, FR-X9b): each local terminal is a terminal keeper of the core `darkpyonix`
//! package, which outlives this server. A restarted server's local node finds the running keepers
//! when its terminals are next listed and attaches to them. They are work in memory, never on the
//! loopback listener: an attach in flight holds the node's work handler and keeps running after
//! [`LocalNode`] is dropped. Dropping it aborts the accept task, which closes the listener;
//! connections already accepted are separate tasks and keep running until they end. At most
//! [`MAX_LOCAL_TERMS`] terminals run at once.

use std::net::SocketAddr;

use anyhow::Context;
use ember_node::api::{self, Node};
use ember_network::node_proto::client::NodeClient;
use ember_network::work::client::WorkClient;
use ember_node::config::NodeConfig;
use ember_server::computers::{LocalComputer, LocalStart};

/// The paths the local node refuses: the server data dir (`EMBER_DATA_DIR`, else `<home>/.ember`,
/// where `ember.db`, `secret.key`, the server token and `accounts/` live) and the OSE data root
/// (`EMBER_OSE_DATA_DIR`, else `<data dir>-runtime/ose-data`, holding connection token files), when
/// it is not inside the data dir. Kept pure so tests need no environment.
///
/// This narrows the `/fs` API only. It is not a sandbox: terminals and agents run as the server
/// user and can read these folders by shell (D37 full authority is unchanged).
pub fn denied_paths(
    data_dir: Option<std::path::PathBuf>,
    ose_dir: Option<std::path::PathBuf>,
    home: Option<std::path::PathBuf>,
) -> Vec<std::path::PathBuf> {
    let non_empty = |p: Option<std::path::PathBuf>| p.filter(|p| !p.as_os_str().is_empty());
    let (data_dir, home) = (non_empty(data_dir), non_empty(home));
    let mut out = Vec::new();
    match (&data_dir, &home) {
        (Some(d), _) => out.push(d.clone()),
        (None, Some(h)) => out.push(h.join(".ember")),
        (None, None) => {}
    }
    if let Ok(ose) = ember_server::runtime_dir::ose_data_root_from(ose_dir, data_dir, home) {
        if !out.iter().any(|p| ose.starts_with(p)) {
            out.push(ose);
        }
    }
    out
}

/// The most terminals the local node runs at once (#474); creating one more is refused with
/// `Conflict` (409 through the relay).
pub const MAX_LOCAL_TERMS: usize = 64;

/// `p` made absolute against the working directory, with a warning, because the server itself
/// uses a relative `EMBER_DATA_DIR` (or `HOME`) relative to its working directory (#534). Dropping
/// it would fail open; the policy refuses relative entries.
fn absolute(var: &str, p: std::path::PathBuf) -> std::path::PathBuf {
    if p.is_absolute() || p.as_os_str().is_empty() {
        return p;
    }
    let abs = std::env::current_dir().map(|d| d.join(&p)).unwrap_or_else(|_| p.clone());
    tracing::warn!(var, given = %p.display(), used = %abs.display(), "relative path made absolute for the local node");
    abs
}

fn denied_from_env() -> Vec<std::path::PathBuf> {
    let var = |k: &str| std::env::var_os(k).map(std::path::PathBuf::from).map(|p| absolute(k, p));
    denied_paths(var("EMBER_DATA_DIR"), var("EMBER_OSE_DATA_DIR"), var("HOME"))
}

/// 32 bytes from the OS random source as 64 lowercase hex characters (#474).
pub fn new_token() -> anyhow::Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no OS randomness for the local node token: {e}"))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// The local node's state dir (editor settings, received files) and socket dir (`None`: the
/// per-user socket directory, SPEC FR-D3a; tests give their own).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalNodeOptions {
    pub state_dir: Option<std::path::PathBuf>,
    pub socket_dir: Option<std::path::PathBuf>,
}

impl LocalNodeOptions {
    /// Pure choice from the inputs: state dir `EMBER_LOCAL_NODE_STATE_DIR` (`state_override`), else
    /// `<data_dir>/local-node`. Its own folder, not `~/.ember/node`, because a standalone ember node
    /// on the same machine locks and owns that one.
    pub fn choose(data_dir: &std::path::Path, state_override: Option<std::path::PathBuf>) -> LocalNodeOptions {
        let state_dir = state_override.filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| data_dir.join("local-node"));
        LocalNodeOptions { state_dir: Some(state_dir), socket_dir: None }
    }

    /// [`LocalNodeOptions::choose`] from the environment.
    pub fn from_env(data_dir: &std::path::Path) -> LocalNodeOptions {
        Self::choose(data_dir, std::env::var_os("EMBER_LOCAL_NODE_STATE_DIR").map(std::path::PathBuf::from))
    }
}

pub struct LocalNode {
    /// Where the node listens (the composed tests probe it).
    pub addr: SocketAddr,
    token: String,
    /// The node's work, handed over in memory (SPEC FR-D1 process structure).
    work: WorkClient,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for LocalNode {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl LocalNode {
    /// Bind `127.0.0.1:0` and serve a node rooted at `$HOME`, refusing the server data dir and the
    /// OSE data root ([`denied_paths`]), with the dirs of [`LocalNodeOptions`].
    /// Needs a Tokio runtime.
    pub fn start_with(opts: &LocalNodeOptions) -> anyhow::Result<LocalNode> {
        Self::start_node(opts, Node::new)
    }

    /// [`LocalNode::start_with`] with the node built by `make` from its configuration (a test
    /// gives the node a fixed DarkPyonix manager with `Node::with_editor`, or its own `darkpyonix`).
    pub fn start_node(opts: &LocalNodeOptions, make: impl FnOnce(NodeConfig) -> anyhow::Result<Node>) -> anyhow::Result<LocalNode> {
        let handle = tokio::runtime::Handle::try_current().context("the local node needs a Tokio runtime")?;
        let token = new_token()?;
        let roots = std::env::var_os("HOME").map(std::path::PathBuf::from).map(|p| absolute("HOME", p)).into_iter().collect();
        let mut config = NodeConfig::new(token.clone(), roots).with_denied(denied_from_env());
        config.state_dir = opts.state_dir.clone();
        config.socket_dir = opts.socket_dir.clone();
        let node = make(config)?;
        node.terms().set_max_running(MAX_LOCAL_TERMS);
        let work = WorkClient::in_process(ember_node::work::handler(node.clone()));
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        std_listener.set_nonblocking(true)?;
        let addr = std_listener.local_addr()?;
        let listener = {
            let _guard = handle.enter();
            tokio::net::TcpListener::from_std(std_listener)?
        };
        let task = handle.spawn(async move {
            if let Err(e) = api::serve(listener, node).await {
                tracing::warn!("local node stopped: {e}");
            }
        });
        Ok(LocalNode { addr, token, work, task })
    }
}

impl LocalComputer for LocalNode {
    fn node_client(&self) -> anyhow::Result<NodeClient> {
        Ok(NodeClient::new_local(format!("http://{}", self.addr), self.token.clone())?)
    }

    fn work(&self) -> WorkClient {
        self.work.clone()
    }
}

/// The start the server binary hands [`ember_server::computers::Computers::set_local_start`].
pub fn start(opts: LocalNodeOptions) -> LocalStart {
    std::sync::Arc::new(move || {
        let node: std::sync::Arc<dyn LocalComputer> = std::sync::Arc::new(LocalNode::start_with(&opts)?);
        Ok(node)
    })
}

