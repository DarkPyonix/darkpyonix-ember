//! This machine's node, composed into the server binary (SPEC FR-D1 process structure, the one
//! exception; FR-W4, #455). The server reaches it only through [`LocalComputer`]: its work in
//! memory ([`WorkClient::in_process`]): description, exec, terminals, files and metrics go there.
//! This starts ONE node for the server's own machine, rooted at `$HOME`, the first time the local
//! computer is used. It binds no port and holds no token: the node serves no HTTP (SPEC FR-X9h,
//! `docs/design/NODE-WORK.md` step 6), so nothing on this machine reaches it but the server's own
//! routes, which stay behind `auth::protect`.
//!
//! Terminals (FR-P9, FR-X9b): each local terminal is a terminal keeper of the core `darkpyonix`
//! package, which outlives this server. A restarted server's local node finds the running keepers
//! when its terminals are next listed and attaches to them. An attach in flight holds the node's
//! work handler and keeps running after [`LocalNode`] is dropped. At most [`MAX_LOCAL_TERMS`]
//! terminals run at once.

use ember_node::api::Node;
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
    /// The node's work, handed over in memory (SPEC FR-D1 process structure).
    work: WorkClient,
    /// The node's path policy (a handle; the roots added through it are the node's, FR-W4e).
    policy: ember_node::policy::PathPolicy,
    /// The node's start (SPEC FR-W4 step 6, FR-W7a): the same task a standalone node runs.
    start: tokio::task::JoinHandle<()>,
}

impl Drop for LocalNode {
    fn drop(&mut self) {
        self.start.abort();
    }
}

impl LocalNode {
    /// A node rooted at `$HOME` (the server adds each local session's folder, FR-W4e), refusing
    /// the server data dir and the OSE data root
    /// ([`denied_paths`]), with the dirs of [`LocalNodeOptions`].
    pub fn start_with(opts: &LocalNodeOptions) -> anyhow::Result<LocalNode> {
        Self::start_node(opts, Node::new)
    }

    /// [`LocalNode::start_with`] with the node built by `make` from its configuration (a test
    /// gives the node a fixed DarkPyonix manager with `Node::with_editor`, or its own `darkpyonix`).
    pub fn start_node(opts: &LocalNodeOptions, make: impl FnOnce(NodeConfig) -> anyhow::Result<Node>) -> anyhow::Result<LocalNode> {
        let roots = std::env::var_os("HOME").map(std::path::PathBuf::from).map(|p| absolute("HOME", p)).into_iter().collect();
        // The local token is only the SOCKS5 listener's password (FR-X9h), and this node runs none.
        let mut config = NodeConfig::new("local", roots).with_denied(denied_from_env());
        config.state_dir = opts.state_dir.clone();
        config.socket_dir = opts.socket_dir.clone();
        let node = make(config)?;
        node.terms().set_max_running(MAX_LOCAL_TERMS);
        let policy = node.policy().clone();
        // One rule for every computer (SPEC FR-W4 step 6, `INTENT.md` D65): the local node starts
        // the way `ember-node` does, installing a missing OSE, then applying kept settings again.
        let start = ember_node::editor_settings::spawn_reapply(&node);
        let work = WorkClient::in_process(ember_node::work::handler(node));
        Ok(LocalNode { work, policy, start })
    }
}

impl LocalComputer for LocalNode {
    fn work(&self) -> WorkClient {
        self.work.clone()
    }

    fn allow_folder(&self, folder: &std::path::Path) -> bool {
        self.policy.add_root(folder)
    }
}

/// The start the server binary hands [`ember_server::computers::Computers::set_local_start`].
pub fn start(opts: LocalNodeOptions) -> LocalStart {
    std::sync::Arc::new(move || {
        let node: std::sync::Arc<dyn LocalComputer> = std::sync::Arc::new(LocalNode::start_with(&opts)?);
        Ok(node)
    })
}

