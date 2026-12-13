//! Daemon configuration from the environment.

use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct NodeConfig {
    /// The node's local token: the password of the optional SOCKS5 listener, its only use. The
    /// node has no other listener, and nothing is checked over the transport, where the
    /// allow-listed peer id is the identity (SPEC `FR-X9h`). Never sent off this computer.
    pub token: String,
    /// Allowed roots for file operations and command working directories.
    pub roots: Vec<PathBuf>,
    /// Paths inside the roots that the file API and command working directories refuse (see
    /// [`crate::policy::PathPolicy::with_denied`]). Default empty.
    pub denied: Vec<PathBuf>,
    /// Where the node's state (the transport key, received files, editor settings) lives.
    pub state_dir: Option<PathBuf>,
    /// The directory of the node's unix sockets. `None`: the per-user socket directory (SPEC
    /// FR-D3a). Tests give their own directory inside the repository.
    pub socket_dir: Option<PathBuf>,
    /// Which destinations egress work may reach (FR-R1); default: enabled, everything allowed.
    pub egress: crate::egress::EgressPolicy,
    /// Where received files go (`FR-F13`); `None`: `<state_dir>/received`.
    pub received_dir: Option<PathBuf>,
    /// Who may start a transfer without an answer on this node (`FR-F15`).
    pub receive: crate::transfers::ReceivePolicy,
}

impl std::fmt::Debug for NodeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeConfig")
            .field("token", &"<redacted>")
            .field("roots", &self.roots)
            .field("denied", &self.denied)
            .field("state_dir", &self.state_dir)
            .field("socket_dir", &self.socket_dir)
            .field("egress", &self.egress)
            .field("received_dir", &self.received_dir)
            .field("receive", &self.receive)
            .finish()
    }
}

impl NodeConfig {
    /// A configuration with no persistent state (tests, embedding).
    pub fn new(token: impl Into<String>, roots: Vec<PathBuf>) -> Self {
        Self {
            token: token.into(),
            roots,
            denied: Vec::new(),
            state_dir: None,
            socket_dir: None,
            egress: Default::default(),
            received_dir: None,
            receive: Default::default(),
        }
    }

    /// Sets the denied paths (builder).
    pub fn with_denied(mut self, denied: Vec<PathBuf>) -> Self {
        self.denied = denied;
        self
    }

    /// - `EMBER_NODE_TOKEN` (non-empty): the node's local token. When it is unset or
    ///   empty, the `node_token` of `<state dir>/enrol.json` is used (written by `ember-node
    ///   enrol`), else a random token for this run; the variable wins when both exist. See
    ///   [`token_from`].
    /// - `EMBER_NODE_ROOTS`: colon-separated allowed roots (default `$HOME`).
    /// - `EMBER_NODE_DENY`: colon-separated paths the file API refuses (default none), see
    ///   [`parse_deny`].
    /// - `EMBER_NODE_STATE_DIR`: state directory (default `$HOME/.ember/node`).
    /// - `EMBER_NODE_RECEIVED_DIR`: received-files folder (default `<state dir>/received`,
    ///   `FR-F13`); `EMBER_NODE_RECEIVE`: `owner` (default), `ask` or `off` (`FR-F15`).
    /// - `EMBER_NODE_EGRESS`, `EMBER_NODE_EGRESS_DENY`: the browser egress policy
    ///   ([`crate::egress::EgressPolicy::from_env`]).
    pub fn from_env() -> anyhow::Result<Self> {
        let state_dir = default_state_dir();
        let (token, source) = token_with_source(std::env::var("EMBER_NODE_TOKEN").ok(), state_dir.as_deref())?;
        // The source is logged, never the value: a stale environment token silently beats a newer
        // enrol.json otherwise.
        match source {
            TokenSource::Env => {
                tracing::info!(source = "EMBER_NODE_TOKEN", "node token source");
                if let Some(dir) = state_dir.as_deref() {
                    if std::fs::symlink_metadata(dir.join(crate::enrol::ENROL_FILE)).is_ok() {
                        tracing::info!("EMBER_NODE_TOKEN is set and takes precedence over enrol.json");
                    }
                }
            }
            TokenSource::EnrolFile => tracing::info!(source = "enrol.json", "node token source"),
            TokenSource::Generated => tracing::info!(source = "generated", "node token source"),
        }
        let roots: Vec<PathBuf> = match std::env::var_os("EMBER_NODE_ROOTS") {
            Some(v) if !v.is_empty() => std::env::split_paths(&v).filter(|p| !p.as_os_str().is_empty()).collect(),
            _ => vec![PathBuf::from(
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .ok_or_else(|| anyhow::anyhow!("neither EMBER_NODE_ROOTS nor HOME is set"))?,
            )],
        };
        let egress = crate::egress::EgressPolicy::from_env()?;
        let denied = parse_deny(std::env::var_os("EMBER_NODE_DENY").as_deref());
        let received_dir = std::env::var_os("EMBER_NODE_RECEIVED_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
        let receive = crate::transfers::ReceivePolicy::parse(std::env::var("EMBER_NODE_RECEIVE").ok().as_deref())?;
        Ok(Self { token, roots, denied, state_dir, socket_dir: None, egress, received_dir, receive })
    }
}

/// The node's local token: a non-empty `env_token` (`EMBER_NODE_TOKEN`) wins;
/// otherwise the `node_token` of `<state dir>/enrol.json`; otherwise 32 random bytes as 64 hex
/// characters, made for this run. A malformed
/// `enrol.json` is an error that names the file and never quotes it.
pub fn token_from(env_token: Option<String>, state_dir: Option<&Path>) -> anyhow::Result<String> {
    token_with_source(env_token, state_dir).map(|(token, _)| token)
}

/// Where the local token came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenSource {
    /// `EMBER_NODE_TOKEN`.
    Env,
    /// `<state dir>/enrol.json`.
    EnrolFile,
    /// Random, for this run.
    Generated,
}

/// [`token_from`] together with the source that supplied the token.
pub fn token_with_source(env_token: Option<String>, state_dir: Option<&Path>) -> anyhow::Result<(String, TokenSource)> {
    if let Some(t) = env_token.filter(|t| !t.is_empty()) {
        return Ok((t, TokenSource::Env));
    }
    if let Some(dir) = state_dir {
        if let Some(e) = crate::enrol::read_enrolment(dir)? {
            return Ok((e.node_token, TokenSource::EnrolFile));
        }
    }
    Ok((random_token()?, TokenSource::Generated))
}

/// 32 bytes from the OS random source as 64 lowercase hex characters.
fn random_token() -> anyhow::Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no OS randomness for the node's local token: {e}"))?;
    Ok(hex::encode(b))
}

/// Splits an `EMBER_NODE_DENY` value like `PATH` (`:` on Unix, `;` on Windows), dropping empty
/// entries. `None` or empty gives no entries.
pub fn parse_deny(value: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    match value {
        Some(v) if !v.is_empty() => std::env::split_paths(v).filter(|p| !p.as_os_str().is_empty()).collect(),
        _ => Vec::new(),
    }
}

/// `EMBER_NODE_STATE_DIR`, else `$HOME/.ember/node`.
pub fn default_state_dir() -> Option<PathBuf> {
    match std::env::var_os("EMBER_NODE_STATE_DIR") {
        Some(v) if !v.is_empty() => Some(PathBuf::from(v)),
        _ => std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(|h| PathBuf::from(h).join(".ember").join("node")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_deny_splits_like_path_and_drops_empty_entries() {
        use std::ffi::OsStr;
        assert!(parse_deny(None).is_empty());
        assert!(parse_deny(Some(OsStr::new(""))).is_empty());
        assert_eq!(parse_deny(Some(OsStr::new("/a/.ember"))), vec![PathBuf::from("/a/.ember")]);
        assert_eq!(
            parse_deny(Some(OsStr::new("/a/.ember::/b/ose-data:"))),
            vec![PathBuf::from("/a/.ember"), PathBuf::from("/b/ose-data")]
        );
    }

    fn enrolled_dir(token: &str) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let e = crate::enrol::Enrolment {
            server: "http://s".into(),
            node_token: token.into(),
            server_peer_id: None,
            name: "n".into(),
            computer_id: "c".into(),
            enrolled_ms: 1,
        };
        let lock = crate::enrol::lock_state_dir(d.path()).unwrap();
        crate::enrol::write_enrolment(&lock, &e, None, false).unwrap();
        drop(lock);
        d
    }

    #[test]
    fn fr_c2_node_config_env_token_wins_over_the_file() {
        let d = enrolled_dir("from-file");
        assert_eq!(token_from(Some("from-env".into()), Some(d.path())).unwrap(), "from-env");
        assert_eq!(token_from(Some("from-env".into()), None).unwrap(), "from-env");
    }

    #[test]
    fn fr_c2_node_config_falls_back_to_the_file_when_the_env_is_unset_or_empty() {
        let d = enrolled_dir("from-file");
        assert_eq!(token_from(None, Some(d.path())).unwrap(), "from-file");
        assert_eq!(token_from(Some(String::new()), Some(d.path())).unwrap(), "from-file");
    }

    #[test]
    fn fr_x9h_node_config_without_env_or_file_makes_a_random_local_token() {
        let d = tempfile::tempdir().unwrap();
        for (env, dir) in [(None, Some(d.path())), (Some(String::new()), Some(d.path())), (None, None)] {
            let a = token_from(env.clone(), dir).unwrap();
            let b = token_from(env, dir).unwrap();
            assert_eq!(a.len(), 64, "{a}");
            assert!(a.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{a}");
            assert_ne!(a, b, "a new token each run");
        }
    }

    #[test]
    fn fr_c2_node_config_token_with_source_reports_env_file_or_error() {
        let d = enrolled_dir("from-file");
        assert_eq!(token_with_source(Some("from-env".into()), Some(d.path())).unwrap(), ("from-env".to_string(), TokenSource::Env));
        assert_eq!(token_with_source(None, Some(d.path())).unwrap(), ("from-file".to_string(), TokenSource::EnrolFile));
        assert_eq!(
            token_with_source(Some(String::new()), Some(d.path())).unwrap(),
            ("from-file".to_string(), TokenSource::EnrolFile)
        );
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(token_with_source(None, Some(empty.path())).unwrap().1, TokenSource::Generated);
        assert_eq!(token_with_source(None, None).unwrap().1, TokenSource::Generated);
    }

    #[test]
    fn fr_c2_node_config_malformed_file_is_an_error_naming_the_file_not_its_contents() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(crate::enrol::ENROL_FILE), "{\"node_token\": \"leaky-secret\" oops").unwrap();
        let err = format!("{:#}", token_from(None, Some(d.path())).unwrap_err());
        assert!(err.contains("enrol.json") && !err.contains("leaky-secret"), "{err}");
    }

    #[test]
    fn node_config_denied_defaults_to_empty_and_has_a_builder() {
        let c = NodeConfig::new("t", vec![PathBuf::from("/r")]);
        assert!(c.denied.is_empty());
        let c = c.with_denied(vec![PathBuf::from("/r/x")]);
        assert_eq!(c.denied, vec![PathBuf::from("/r/x")]);
    }
}
