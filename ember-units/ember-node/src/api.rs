//! The node's state, [`Node`]: what its work receiver (`crate::work`) acts on. The node serves no
//! HTTP (SPEC `FR-X9h`, `docs/design/NODE-WORK.md` step 6): commands, persistent terminal
//! sessions ([`crate::term`]), file operations, file watching, the file receiver
//! ([`crate::transfers`]), the computer's description, environment and metrics, background jobs
//! and the node's event log are work on the transport service `ember-work`, which admits only
//! allow-listed peers (SPEC `FR-X7`, `FR-X9b`, `FR-X9d`, `FR-X9j`, `FR-X9m`, `FR-X9n`,
//! `FR-X10a`); jobs are unaffected by any connection. The remote browser's SOCKS5 egress (FR-R1)
//! is the egress work service; an optional plain SOCKS5 listener is in [`crate::egress`].

use std::sync::Arc;

use crate::config::NodeConfig;
use crate::jobs::Jobs;
use crate::editor_manager::{EditorRelays, ManagerSource};
use crate::policy::PathPolicy;
use crate::term::Terms;

struct Inner {
    /// The node's state directory (`NodeConfig::state_dir`).
    state_dir: Option<std::path::PathBuf>,
    policy: PathPolicy,
    jobs: Arc<Jobs>,
    terms: Arc<Terms>,
    egress: Arc<crate::egress::EgressPolicy>,
    /// The file receiver (`FR-F13`).
    transfers: Arc<crate::transfers::Receiver>,
    /// The editor launches and relays of this computer's projects, through the DarkPyonix
    /// manager (`FR-W4b`, D55).
    editor: Arc<EditorRelays>,
    /// The editor settings the server sent and the last apply (`FR-W7a`, D56).
    editor_settings: Arc<crate::editor_settings::EditorSettingsHost>,
    /// Serialises writes so a hash precondition and the rename that follows it are atomic with
    /// respect to other writes through this daemon.
    write_lock: tokio::sync::Mutex<()>,
    /// Bounds of file watching (`FR-W4d`).
    watch_limits: crate::fs_watch::WatchLimits,
    /// Watches held by all watch streams together.
    watch_total: Arc<std::sync::atomic::AtomicUsize>,
    /// The shims of the CLIs registered on the server (`FR-X8`); `None`: this node makes none.
    server_cli_shims: Option<Arc<crate::server_cli::ServerCliShims>>,
}

/// Daemon state; cheap to clone.
#[derive(Clone)]
pub struct Node(Arc<Inner>);

impl Node {
    /// A node whose editor work asks the DarkPyonix manager named by `<state dir>/manager.json`,
    /// else by `DARKPYONIX_MANAGER_URL` and `DARKPYONIX_TOKEN` (SPEC FR-W4b, D55).
    pub fn new(config: NodeConfig) -> anyhow::Result<Self> {
        let source = ManagerSource::discover(config.state_dir.clone());
        Self::with_editor(config, Arc::new(EditorRelays::new(source)))
    }

    /// A node whose editor work uses `editor` (tests: a fixed or absent manager, other limits).
    pub fn with_editor(config: NodeConfig, editor: Arc<EditorRelays>) -> anyhow::Result<Self> {
        anyhow::ensure!(!config.token.is_empty(), "token must not be empty");
        let jobs = Jobs::new();
        // Terminals are core keepers (FR-P9), started and listed by the DarkPyonix CLI.
        let terms = Terms::new(
            crate::term::keeper::Cli::new(crate::editor_settings::darkpyonix_bin(std::env::var_os(crate::editor_settings::ENV_BIN))),
            jobs.clone(),
        );
        let transfers = Arc::new(crate::transfers::Receiver::open(
            config.state_dir.as_deref(),
            config.received_dir.as_deref(),
            config.receive,
        )?);
        let editor_settings = Arc::new(crate::editor_settings::EditorSettingsHost::new(
            config.state_dir.clone(),
            crate::editor_settings::Cli::from_env(),
        ));
        Ok(Self(Arc::new(Inner {
            state_dir: config.state_dir.clone(),
            policy: PathPolicy::with_denied(config.roots, config.denied)?,
            jobs,
            terms,
            egress: Arc::new(config.egress),
            transfers,
            editor,
            editor_settings,
            write_lock: tokio::sync::Mutex::new(()),
            watch_limits: crate::fs_watch::WatchLimits::default(),
            watch_total: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            server_cli_shims: None,
        })))
    }

    /// The node's state directory (`EMBER_NODE_STATE_DIR`, else `$HOME/.ember/node`; the local
    /// node's own), or `None` when it has none.
    pub fn state_dir(&self) -> Option<&std::path::Path> {
        self.0.state_dir.as_deref()
    }

    /// The editor launches and relays of this node (`FR-W4b`, D55).
    pub fn editor(&self) -> &Arc<EditorRelays> {
        &self.0.editor
    }

    /// The editor settings of this node (`FR-W7a`, D56).
    pub fn editor_settings(&self) -> &Arc<crate::editor_settings::EditorSettingsHost> {
        &self.0.editor_settings
    }

    /// The same node running `bin` as the DarkPyonix CLI instead of [`crate::editor_settings::ENV_BIN`]
    /// or `darkpyonix` on `PATH` (tests). Call it before the node is cloned.
    pub fn with_darkpyonix_bin(mut self, bin: impl Into<std::path::PathBuf>) -> Self {
        let inner = Arc::get_mut(&mut self.0).expect("with_darkpyonix_bin before the node is shared");
        let state_dir = inner.editor_settings.state_dir().map(std::path::Path::to_path_buf);
        let bin = bin.into();
        inner.terms.set_cli(crate::term::keeper::Cli::new(bin.clone()));
        let cli = crate::editor_settings::Cli::new(bin);
        inner.editor_settings = Arc::new(crate::editor_settings::EditorSettingsHost::new(state_dir, cli));
        self
    }

    pub fn jobs(&self) -> &Arc<Jobs> {
        &self.0.jobs
    }

    pub fn terms(&self) -> &Arc<Terms> {
        &self.0.terms
    }

    pub fn policy(&self) -> &PathPolicy {
        &self.0.policy
    }

    /// Serialises the operations that change files (`crate::work`).
    pub(crate) fn write_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.0.write_lock
    }

    pub fn transfers(&self) -> &Arc<crate::transfers::Receiver> {
        &self.0.transfers
    }

    /// The same node with other watch bounds (`FR-W4d`). Call it before the node is cloned.
    pub fn with_watch_limits(mut self, limits: crate::fs_watch::WatchLimits) -> Self {
        Arc::get_mut(&mut self.0).expect("with_watch_limits before the node is shared").watch_limits = limits;
        self
    }

    pub fn watch_limits(&self) -> &crate::fs_watch::WatchLimits {
        &self.0.watch_limits
    }

    pub(crate) fn watch_total(&self) -> &Arc<std::sync::atomic::AtomicUsize> {
        &self.0.watch_total
    }

    /// The same node making shims for the CLIs registered on the server with `shims` (`FR-X8`,
    /// [`crate::server_cli::start`]). Call it before the node is cloned.
    pub fn with_server_cli_shims(mut self, shims: Arc<crate::server_cli::ServerCliShims>) -> Self {
        Arc::get_mut(&mut self.0).expect("with_server_cli_shims before the node is shared").server_cli_shims = Some(shims);
        self
    }

    /// The shims of the CLIs registered on the server, when this node makes them.
    pub fn server_cli_shims(&self) -> Option<&Arc<crate::server_cli::ServerCliShims>> {
        self.0.server_cli_shims.as_ref()
    }

    pub fn egress_policy(&self) -> &Arc<crate::egress::EgressPolicy> {
        &self.0.egress
    }
}
