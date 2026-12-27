use std::time::Duration;

use ember_node::api::Node;
use ember_node::config::{self, NodeConfig};
use ember_node::hub;
use ember_node::transport;
use ember_network::hub::RegistrationStore;
use ember_network::Network;

/// Configuration from the environment:
/// - `EMBER_NODE_TOKEN`: the node's local token, the SOCKS5 listener's password (default: the
///   `node_token` of `enrol.json`, else random for this run). The node serves no HTTP; nothing
///   served over the transport checks a token: the allow-listed peer id is the identity (FR-X9h)
/// - `EMBER_NODE_ROOTS`: colon-separated allowed roots (default `$HOME`)
/// - `EMBER_NODE_DENY`: colon-separated paths inside the roots that the file API refuses (default
///   none; a node refuses nothing beyond its roots unless asked)
/// - `EMBER_NODE_STATE_DIR`: the transport key, the enrolment and the node's other state
///   (default `$HOME/.ember/node`)
/// - The peer-to-peer transport always runs (FR-X9h): work on service `ember-work`, key in
///   `<state dir>/transport.key`; the peer id and address are printed at start
/// - `EMBER_NODE_ALLOWED_PEERS` and `<state dir>/allowed-peers`: peer ids (ember servers) allowed
///   to connect over the transport (FR-N3); SIGHUP reloads the file and disconnects removed peers
/// - `EMBER_RELAY_URL`: relay server(s) for the transport (overrides the hub's relay)
/// - `EMBER_HUB_URL`: the darkpyonix.dev hub (default `https://api.darkpyonix.dev`, `off` disables);
///   `ember-node hub register` joins this computer to the user's GitHub account there (the
///   registration is kept in `<state dir>/hub.json`); a registered node publishes its address
///   through the hub and uses its relay (FR-N2). `EMBER_NODE_HUB_ALLOW_SERVERS=1` also admits
///   the account's main servers over the transport
/// - `EMBER_NODE_EGRESS=off`: refuse egress work (the remote browser's SOCKS5 exit, FR-R1)
/// - `EMBER_NODE_EGRESS_DENY`: denied egress destinations (`private`, `link-local`, `loopback`,
///   CIDRs; default none)
/// - `EMBER_NODE_SOCKS_LISTEN`: also serve plain SOCKS5 on this address (loopback clients need no
///   authentication; others use the local token as RFC 1929 password)
///
/// `ember-node __sandbox-run …` supervises a sandboxed command (see `ember_platform::sandbox`).
/// `ember-node sandbox setup [--state-dir <dir>]` provisions the elevated Windows sandbox once,
/// from an administrator terminal (SPEC FR-X9l, `ember_platform::sandbox::windows::setup`).
/// `ember-node hub <register [--name N] | status | forget>` manages the hub registration.
/// `ember-node enrol <code> --server <url>` joins this computer to an ember server (`enrol_cli`).
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(ember_platform::sandbox::SUPERVISOR_SUBCOMMAND) {
        // The supervisor of a sandboxed command with placeholders: no runtime, no logging.
        std::process::exit(ember_platform::sandbox::supervisor_main(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("sandbox") {
        std::process::exit(sandbox_cli(&args[2..]));
    }
    // Keys in the OS keystore where available (FR-S13, EMBER_KEYSTORE=file|os|auto).
    ember_network::keystore::install_from_env()?;
    if args.get(1).map(String::as_str) == Some("hub") {
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(ember_node::hub::cli(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("enrol") {
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(ember_node::enrol_cli::cli(&args[2..]));
        if let Err(e) = result {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(serve())
}

/// `ember-node sandbox setup [--state-dir <dir>]`: the elevated Windows sandbox's one-time setup
/// for the node whose state directory is `<dir>` (default `EMBER_NODE_STATE_DIR`, else
/// `$HOME/.ember/node`). Exit status 0 when done, 1 when it failed, 2 on a usage error.
fn sandbox_cli(args: &[String]) -> i32 {
    const USAGE: &str = "usage: ember-node sandbox setup [--state-dir <dir>]";
    if args.first().map(String::as_str) != Some("setup") {
        eprintln!("{USAGE}");
        return 2;
    }
    let mut state_dir = config::default_state_dir();
    let mut it = args[1..].iter();
    while let Some(arg) = it.next() {
        match (arg.as_str(), it.next()) {
            ("--state-dir", Some(dir)) => state_dir = Some(std::path::PathBuf::from(dir)),
            _ => {
                eprintln!("{USAGE}");
                return 2;
            }
        }
    }
    let Some(state_dir) = state_dir else {
        eprintln!("error: no state dir (pass --state-dir, or set EMBER_NODE_STATE_DIR or HOME)");
        return 2;
    };
    #[cfg(windows)]
    {
        match ember_platform::sandbox::windows::setup::run(&state_dir) {
            Ok(done) => {
                for line in done {
                    println!("{line}");
                }
                println!("the elevated Windows sandbox is set up for the node in {}", state_dir.display());
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("error: ember-node sandbox setup provisions the elevated Windows sandbox, and {} is not on Windows", state_dir.display());
        1
    }
}

async fn serve() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cfg = NodeConfig::from_env()?;
    let state_dir = cfg.state_dir.clone();
    let socket_dir = cfg.socket_dir.clone();
    let token = cfg.token.clone();
    // FR-W4b (D55): the editor server is the DarkPyonix manager's; the node only asks it for
    // launches and relays bytes to it.
    let node = Node::new(cfg)?;
    // The shims of the CLIs registered on the server; each work binds its own socket.
    let shim_exe = ember_node::server_cli::shim_beside_current_exe();
    let node = match ember_node::server_cli::start(state_dir.as_deref(), socket_dir, shim_exe) {
        Some(shims) => node.with_server_cli_shims(shims),
        None => node,
    };
    // FR-W4 step 6 (D65) and FR-W7a (D56): once the manager answers, a missing OSE is installed,
    // then the editor settings the server sent last are applied again.
    let _reapply = ember_node::editor_settings::spawn_reapply(&node);
    if let Some(socks) = std::env::var("EMBER_NODE_SOCKS_LISTEN").ok().filter(|s| !s.is_empty()) {
        let listener = tokio::net::TcpListener::bind(socks.parse::<std::net::SocketAddr>()?).await?;
        tracing::info!("SOCKS5 egress listening on {}", listener.local_addr()?);
        tokio::spawn(ember_node::egress::serve_listener(listener, token.clone(), node.egress_policy().clone()));
    }

    // Every node is on the transport (FR-X9h): it takes work only from its enrolled server.
    let (network, taking_work) = {
        let dir = state_dir.clone().ok_or_else(|| {
            anyhow::anyhow!("the node's transport needs a state dir for its key (EMBER_NODE_STATE_DIR or HOME)")
        })?;
        let network = Network::start(transport::network_config(&dir)?).await?;
        let allowed = transport::allowed_peers(Some(&dir))?;
        if allowed.is_empty() {
            tracing::warn!(
                "no allowed peers: every transport connection will be refused. Add the ember server's                  peer id to {} or {}",
                transport::allowed_peers_file(&dir).display(),
                transport::ALLOWED_PEERS_ENV
            );
        }
        network.gate().set_allowed(allowed.iter().copied());
        let allow_servers = hub::allow_servers_from_env();
        if let Some(reg) = hub::active_registration(&dir)? {
            tracing::info!(hub = %reg.hub_url, name = %reg.device.name, "registered with the hub");
        } else if hub::registration_file(&dir).load()?.is_some() {
            tracing::error!("the hub removed this node; it is not published there (ember-node hub status)");
        }
        // Give the endpoint a moment to reach its relay, so the printed address includes it.
        network.wait_online(Duration::from_secs(5)).await;
        let addr = network.local_addr();
        // Printed (not only logged) so it can be pasted into the server's computer registration.
        println!("ember node peer id: {}", network.peer_id());
        println!("ember node peer addr: {}", serde_json::to_string(&addr)?);
        tracing::info!(
            peer = %network.peer_id(),
            service = ember_network::work::SERVICE,
            roots = ?node.policy().roots(),
            allowed = allowed.len(),
            "ember node serving over the transport"
        );
        // The hub registration: noticing removal, and (opt-in) admitting the account's servers.
        #[allow(unused_variables, unused_mut)]
        let mut watch = Some(hub::spawn_watch(&dir, network.clone(), allowed.clone(), allow_servers, hub::WATCH_PERIOD));
        #[cfg(unix)]
        {
            // SIGHUP re-reads the allow-list; peers no longer listed are disconnected (FR-N3).
            // It also picks up a registration made since start (`ember-node hub register`).
            let dir = dir.clone();
            let network = network.clone();
            tokio::spawn(async move {
                use tokio::signal::unix::{signal, SignalKind};
                let Ok(mut hup) = signal(SignalKind::hangup()) else { return };
                while hup.recv().await.is_some() {
                    match transport::allowed_peers(Some(&dir)) {
                        Ok(list) => {
                            let n = list.len();
                            let closed = network.gate().set_allowed(list.iter().copied());
                            tracing::info!(allowed = n, closed, "reloaded allowed peers");
                            if let Ok(Some(_)) = hub::active_registration(&dir) {
                                match hub::enrolment(&dir) {
                                    Ok(Some(hub)) => {
                                        if let Err(e) = network.join_hub(&hub).await {
                                            tracing::warn!("could not apply the hub registration: {e}");
                                        }
                                    }
                                    Ok(None) => {}
                                    Err(e) => tracing::warn!("could not read the hub registration: {e:#}"),
                                }
                                if let Some(old) = watch.take() {
                                    old.abort();
                                }
                                watch = Some(hub::spawn_watch(&dir, network.clone(), list, allow_servers, hub::WATCH_PERIOD));
                            }
                        }
                        Err(e) => tracing::warn!("could not reload allowed peers: {e:#}"),
                    }
                }
            });
        }
        // The work receiver (FR-X9a), the node's one service.
        let taking_work = ember_node::work::serve(&network, node)?;
        (network, taking_work)
    };

    tokio::select! {
        _ = taking_work => {}
        _ = shutdown_signal() => {}
    }
    network.close().await;
    Ok(())
}

#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
