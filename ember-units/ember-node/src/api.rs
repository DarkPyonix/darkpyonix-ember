//! The daemon's HTTP API. Routes carry no version prefix. It serves one route, open on the
//! loopback TCP listener and over the transport alike (the transport admits only allow-listed
//! peers before any request is read, SPEC `FR-X9h`):
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | GET  | `/health` | → [`Health`] |
//!
//! Commands, persistent terminal sessions ([`crate::term`]), file operations, file watching, the
//! file receiver ([`crate::transfers`]), the computer's environment and metrics, background jobs
//! and the node's event log run as work, not as routes (`crate::work`, SPEC `FR-X7`, `FR-X9b`,
//! `FR-X9d`, `FR-X9j`, `FR-X9m`, `FR-X9n`); jobs are unaffected by any connection.
//!
//! The router is transport-agnostic: [`serve`] accepts any [`axum::serve::Listener`], so the same
//! API runs over TCP and over the peer-to-peer transport ([`crate::transport`], service
//! `ember-node`, peer allow-list in front). The remote browser's SOCKS5 egress (FR-R1) is the
//! egress work service, which admits only the enrolled server; an optional plain SOCKS5
//! listener is in [`crate::egress`].

use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};

use crate::config::NodeConfig;
use crate::jobs::Jobs;
use crate::editor_manager::{EditorRelays, ManagerSource};
use crate::policy::{PathPolicy, PolicyError};
use ember_network::node_proto::*;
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
}

/// Daemon state; cheap to clone.
#[derive(Clone)]
pub struct Node(Arc<Inner>);

impl Node {
    /// A node whose `/ide` routes ask the DarkPyonix manager named by `<state dir>/manager.json`,
    /// else by `DARKPYONIX_MANAGER_URL` and `DARKPYONIX_TOKEN` (SPEC FR-W4b, D55).
    pub fn new(config: NodeConfig) -> anyhow::Result<Self> {
        let source = ManagerSource::discover(config.state_dir.clone());
        Self::with_editor(config, Arc::new(EditorRelays::new(source)))
    }

    /// A node whose `/ide` routes use `editor` (tests: a fixed or absent manager, other limits).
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

    /// Serialises the operations that change files (`crate::work`), as the write routes do.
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

    pub fn egress_policy(&self) -> &Arc<crate::egress::EgressPolicy> {
        &self.0.egress
    }
}

/// Serve the API on a TCP listener until the future is dropped.
pub async fn serve<L>(listener: L, node: Node) -> std::io::Result<()>
where
    L: axum::serve::Listener,
    L::Addr: std::fmt::Debug,
{
    axum::serve(listener, router(node)).await
}

/// Serve the API on a listener that admits only allow-listed peers (the transport, SPEC
/// `FR-X9h`) until the future is dropped.
pub async fn serve_peer<L>(listener: L, node: Node) -> std::io::Result<()>
where
    L: axum::serve::Listener,
    L::Addr: std::fmt::Debug,
{
    axum::serve(listener, router(node)).await
}

/// The API, the same on the loopback TCP listener and over the transport.
pub fn router(node: Node) -> Router {
    Router::new()
        .route("/health", get(health))
        .with_state(node)
}

// ---------------------------------------------------------------------------------------------
// Errors

pub(crate) struct ApiError(StatusCode, ErrorBody);

impl ApiError {
    pub(crate) fn new(status: StatusCode, code: ErrorCode, msg: impl Into<String>) -> Self {
        ApiError(status, ErrorBody { code, error: msg.into(), actual_sha256: None, errno: None })
    }

    pub(crate) fn git_policy_failure(self) -> ember_network::work::GitFailure {
        use ember_network::work::{GitFailure, GitFailureCode};
        let code = match self.1.code {
            ErrorCode::ForbiddenPath => GitFailureCode::ForbiddenPath,
            ErrorCode::NotFound => GitFailureCode::NotFound,
            ErrorCode::BadRequest => GitFailureCode::BadRequest,
            _ => GitFailureCode::Internal,
        };
        GitFailure { code: code as i32, message: self.1.error }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

impl From<PolicyError> for ApiError {
    fn from(e: PolicyError) -> Self {
        match &e {
            PolicyError::NotAbsolute(_) => ApiError::new(StatusCode::BAD_REQUEST, ErrorCode::BadRequest, e.to_string()),
            PolicyError::Outside(_) => ApiError::new(StatusCode::FORBIDDEN, ErrorCode::ForbiddenPath, e.to_string()),
            PolicyError::Io(_, io) if io.kind() == std::io::ErrorKind::NotFound => {
                ApiError::new(StatusCode::NOT_FOUND, ErrorCode::NotFound, e.to_string())
            }
            // A NUL byte or similar malformed path is the caller's error, not the node's.
            PolicyError::Io(_, io) if io.kind() == std::io::ErrorKind::InvalidInput => {
                ApiError::new(StatusCode::BAD_REQUEST, ErrorCode::BadRequest, e.to_string())
            }
            // Linux canonicalize answers ENOTDIR for a trailing slash after a file (macOS drops
            // the slash, handled in `resolve_existing`); like ENAMETOOLONG and ELOOP it is the
            // caller's path, not the node's fault.
            PolicyError::Io(_, io)
                if matches!(ember_platform::fs::io_errno(io), Some("ENOTDIR" | "EINVAL" | "ENAMETOOLONG" | "ELOOP")) =>
            {
                ApiError::new(StatusCode::BAD_REQUEST, ErrorCode::BadRequest, e.to_string())
            }
            PolicyError::Io(..) => ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal, e.to_string()),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Handlers

/// Healthy, with the computer's OS and the kinds of work this node takes (FR-X10a).
async fn health() -> Json<Health> {
    Json(crate::metrics::health())
}
