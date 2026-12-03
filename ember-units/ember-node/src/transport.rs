//! Serving the node API over the peer-to-peer transport (SPEC `FR-N1`, `FR-N3`, `FR-N5`).
//!
//! The node API is served on transport service [`NODE_SERVICE`] through [`HttpListener`]
//! ([`crate::api::peer_router`]): one transport stream = one HTTP/1.1 connection,
//! so WebSockets (exec, events, exec-server, terminal attach) work unchanged.
//!
//! **Device authentication (`FR-N3`).** Only peers on the allow-list may connect; others are
//! closed at accept, before any request is read. The list is the ember server(s) this node
//! serves, from `EMBER_NODE_ALLOWED_PEERS` and `<state dir>/allowed-peers`. Re-reading the file
//! (SIGHUP to the daemon) drops connections of peers no longer listed: that is revocation on
//! the node side. No bearer token is checked over the transport: the peer id on the allow-list
//! is the identity (SPEC `FR-X9h`).
//!
//! Configuration:
//! - The transport always runs (SPEC `FR-X9h`): no setting turns it off.
//!   `EMBER_NODE_TRANSPORT=only` serves it instead of the TCP listener (then no `local.json` is
//!   written and local programs cannot find the daemon); anything else keeps the TCP listener of
//!   the routes that are not work yet beside it.
//! - `<state dir>/transport.key`: the node's persistent identity (created on first start, 0600).
//! - `EMBER_NODE_TRANSPORT_LISTEN` ([`LISTEN_ENV`]): the `ip:port` the letify listener binds, so
//!   the address given at registration (`POST /api/computers {addrs}`, SPEC `FR-X9h`) stays
//!   valid; unset, a random port on every address, which the node does not advertise.
//! - `EMBER_RELAY_URL`: relay servers (see `ember_network::transport::RELAY_URL_ENV`); overrides the hub's.
//! - `<state dir>/hub.json`: the node's darkpyonix.dev registration (`ember-node hub register`,
//!   [`crate::hub`]). When present, the node publishes its address to the hub's directory and
//!   uses the hub's relay, so the server finds it by peer id alone (`FR-N2`).

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};

use ember_network::transport::http::HttpListener;
use ember_network::transport::{PeerGate, PeerId, Transport};

use crate::api::{self, Node};
use ember_network::node_proto::NODE_SERVICE;

/// The fixed address the node's letify listener binds (SPEC `FR-X9h`), `ip:port`.
pub const LISTEN_ENV: &str = "EMBER_NODE_TRANSPORT_LISTEN";

/// Parses a [`LISTEN_ENV`] value: `None` or empty is `Ok(None)`; anything that is not an
/// `ip:port` with a port other than 0 is an error naming the variable, so a typo stops the start
/// instead of falling back to a random port.
pub fn listen_from(value: Option<&str>) -> anyhow::Result<Option<std::net::SocketAddr>> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else { return Ok(None) };
    let addr: std::net::SocketAddr =
        v.parse().map_err(|e| anyhow::anyhow!("{LISTEN_ENV}={v:?} is not an ip:port address ({e}); for example 0.0.0.0:7445"))?;
    if addr.port() == 0 {
        anyhow::bail!("{LISTEN_ENV}={v:?} names port 0, a random port; leave {LISTEN_ENV} unset for that");
    }
    Ok(Some(addr))
}

pub const ENABLE_ENV: &str = "EMBER_NODE_TRANSPORT";
pub const ALLOWED_PEERS_ENV: &str = "EMBER_NODE_ALLOWED_PEERS";
/// One peer id (64 hex chars) per line; blank lines and `#` comments are ignored.
pub const ALLOWED_PEERS_FILE: &str = "allowed-peers";
pub const KEY_FILE: &str = "transport.key";

/// Which listeners the daemon runs beside its transport, which always runs (SPEC `FR-X9h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportMode {
    /// The transport and the TCP listener (default).
    Also,
    /// The transport only.
    Only,
}

impl TransportMode {
    /// `only` is [`TransportMode::Only`]; every other value, including one that used to turn
    /// the transport off, is [`TransportMode::Also`], because a node always runs its transport.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "only" => Self::Only,
            "" | "1" | "on" | "true" | "yes" => Self::Also,
            other => {
                tracing::warn!("{ENABLE_ENV}={other:?} does not turn the transport off (FR-X9h); serving it beside TCP");
                Self::Also
            }
        }
    }

    pub fn from_env() -> Self {
        Self::parse(&std::env::var(ENABLE_ENV).unwrap_or_default())
    }

    pub fn tcp(self) -> bool {
        self != Self::Only
    }

    /// Always true: no mode turns the transport off (SPEC `FR-X9h`).
    pub fn transport(self) -> bool {
        true
    }
}

/// Parses peer ids separated by commas, whitespace or newlines; `#` starts a comment.
pub fn parse_peer_list(text: &str) -> anyhow::Result<Vec<PeerId>> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default();
        for item in line.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()) {
            let peer: PeerId = item.parse().map_err(|e| anyhow::anyhow!("allowed peer {item:?}: {e}"))?;
            if !out.contains(&peer) {
                out.push(peer);
            }
        }
    }
    Ok(out)
}

/// `<state dir>/allowed-peers`.
pub fn allowed_peers_file(state_dir: &Path) -> PathBuf {
    state_dir.join(ALLOWED_PEERS_FILE)
}

/// The allow-list: `EMBER_NODE_ALLOWED_PEERS` plus the state dir's `allowed-peers` file (a
/// missing file is an empty list).
pub fn allowed_peers(state_dir: Option<&Path>) -> anyhow::Result<Vec<PeerId>> {
    let mut peers = parse_peer_list(&std::env::var(ALLOWED_PEERS_ENV).unwrap_or_default())?;
    if let Some(dir) = state_dir {
        match std::fs::read_to_string(allowed_peers_file(dir)) {
            Ok(text) => {
                for p in parse_peer_list(&text)? {
                    if !peers.contains(&p) {
                        peers.push(p);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(peers)
}

/// Binds the real transport with the node's persistent key (`<state dir>/transport.key`): with
/// the hub's relay and directory when the node is registered ([`crate::hub::discovered_transport_config`]),
/// otherwise with the relay from `EMBER_RELAY_URL`.
pub async fn bind(state_dir: &Path) -> anyhow::Result<Transport> {
    let key = ember_network::node_proto::keystore::load_transport_key(&state_dir.join(KEY_FILE))?;
    let mut cfg = crate::hub::discovered_transport_config(state_dir, key).await?;
    if let Some(addr) = listen_from(std::env::var(LISTEN_ENV).ok().as_deref())? {
        cfg.bind_addr = Some(addr);
    }
    Ok(Transport::bind(cfg).await?)
}

/// Starts listening on [`NODE_SERVICE`] now and returns the future that serves the node API to
/// peers `gate` admits (until dropped, or forever once the transport closes).
pub fn serve(
    transport: &Transport,
    node: Node,
    gate: PeerGate,
) -> io::Result<impl Future<Output = io::Result<()>> + Send + 'static> {
    let listener = transport.listen(NODE_SERVICE).map_err(io::Error::other)?;
    // A backend that enforces admission below the gate is told about every allow and revoke.
    gate.attach(transport);
    Ok(api::serve_peer(HttpListener::with_gate(listener, gate), node))
}

#[cfg(test)]
mod tests {
    /// FR-X9h: the listen address is an `ip:port` with a real port, or unset.
    #[test]
    fn fr_x9h_node_transport_listen_parses_or_names_the_variable() {
        use super::listen_from;
        assert_eq!(listen_from(None).unwrap(), None);
        assert_eq!(listen_from(Some("  ")).unwrap(), None);
        assert_eq!(listen_from(Some("127.0.0.1:7445")).unwrap(), Some("127.0.0.1:7445".parse().unwrap()));
        assert!(listen_from(Some("7445")).unwrap_err().to_string().contains(super::LISTEN_ENV));
        assert!(listen_from(Some("0.0.0.0:0")).unwrap_err().to_string().contains("port 0"));
    }

    use super::*;
    use ember_network::transport::SecretKey;

    #[test]
    fn fr_x9h_no_setting_turns_the_transport_off() {
        for value in ["", "0", "off", "false", "no", "1", "on", "only", "maybe"] {
            assert!(TransportMode::parse(value).transport(), "{value:?} turned the transport off");
        }
        assert!(TransportMode::parse("").tcp());
        assert!(!TransportMode::parse("only").tcp());
    }

    #[test]
    fn modes_and_peer_lists_parse() {
        assert_eq!(TransportMode::parse("1"), TransportMode::Also);
        assert_eq!(TransportMode::parse("only"), TransportMode::Only);

        let a = SecretKey::generate().peer_id();
        let b = SecretKey::generate().peer_id();
        let text = format!("# servers\n{a}  # home\n\n{b},{a}\n");
        assert_eq!(parse_peer_list(&text).unwrap(), vec![a, b]);
        assert!(parse_peer_list("not-a-key").is_err());

        let dir = tempfile::tempdir().unwrap();
        assert!(allowed_peers(Some(dir.path())).unwrap().is_empty() || std::env::var(ALLOWED_PEERS_ENV).is_ok());
        std::fs::write(allowed_peers_file(dir.path()), format!("{b}\n")).unwrap();
        assert!(allowed_peers(Some(dir.path())).unwrap().contains(&b));
    }
}
