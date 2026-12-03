use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use ember_node::api::{self, Node};
use ember_node::config::{self, LocalEndpoint, NodeConfig};
use ember_node::hub;
use ember_node::transport;
use ember_platform::pty;
use ember_network::transport::PeerGate;

/// Configuration from the environment:
/// - `EMBER_NODE_LISTEN`: the loopback TCP listener for programs on this computer (`ember-term`,
///   the VS Code companion; default `127.0.0.1:8741`)
/// - `EMBER_NODE_TOKEN`: that listener's bearer token (default: the `node_token` of
///   `enrol.json`, else random for this run; written to `local.json`). Nothing served over the
///   transport checks a token: the allow-listed peer id is the identity (FR-X9h)
/// - `EMBER_NODE_ROOTS`: colon-separated allowed roots (default `$HOME`)
/// - `EMBER_NODE_DENY`: colon-separated paths inside the roots that the file API refuses (default
///   none; a node refuses nothing beyond its roots unless asked)
/// - `EMBER_NODE_STATE_DIR`: persistent terminal metadata and `local.json` (default
///   `$HOME/.ember/node`)
/// - `EMBER_NODE_KEEP_PTY=0`: do not start PTY keepers (terminal sessions end with the daemon)
/// - The peer-to-peer transport always runs (FR-X9h): work on service `ember-work` and the API on
///   `ember-node`, key in `<state dir>/transport.key`; the peer id and address are printed at
///   start. `EMBER_NODE_TRANSPORT=only` drops the TCP listener; no value turns the transport off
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
/// `ember-node __keep-pty …` is the internal PTY keeper (see `ember_platform::pty`).
/// `ember-node __sandbox-run …` supervises a sandboxed command (see `ember_platform::sandbox`).
/// `ember-node sandbox setup [--state-dir <dir>]` provisions the elevated Windows sandbox once,
/// from an administrator terminal (SPEC FR-X9l, `ember_platform::sandbox::windows::setup`).
/// `ember-node hub <register [--name N] | status | forget>` manages the hub registration.
/// `ember-node enrol <code> --server <url>` joins this computer to an ember server (`enrol_cli`).
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(pty::KEEPER_SUBCOMMAND) {
        // No runtime, no logging: the keeper is a few hundred kilobytes that hold one fd.
        std::process::exit(pty::keeper_main(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some(ember_platform::sandbox::SUPERVISOR_SUBCOMMAND) {
        // The supervisor of a sandboxed command with placeholders: no runtime, no logging.
        std::process::exit(ember_platform::sandbox::supervisor_main(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("sandbox") {
        std::process::exit(sandbox_cli(&args[2..]));
    }
    // Keys in the OS keystore where available (FR-S13, EMBER_KEYSTORE=file|os|auto).
    ember_network::node_proto::keystore::install_from_env()?;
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
    let token = cfg.token.clone();
    let mode = transport::TransportMode::from_env();
    // FR-W4b (D55): the editor server is the DarkPyonix manager's; the node only asks it for
    // launches and relays bytes to it.
    let node = Node::new(cfg)?;
    // FR-W7a (D56): the editor settings the server sent last are applied again at start, once the
    // manager answers.
    let _reapply = ember_node::editor_settings::spawn_reapply(&node);
    if let Some(socks) = std::env::var("EMBER_NODE_SOCKS_LISTEN").ok().filter(|s| !s.is_empty()) {
        let listener = tokio::net::TcpListener::bind(socks.parse::<std::net::SocketAddr>()?).await?;
        tracing::info!("SOCKS5 egress listening on {}", listener.local_addr()?);
        tokio::spawn(ember_node::egress::serve_listener(listener, token.clone(), node.egress_policy().clone()));
    }

    // Every listener serves the same router (`api::serve` takes any `axum::serve::Listener`).
    let mut servers: Vec<Pin<Box<dyn Future<Output = std::io::Result<()>> + Send>>> = Vec::new();

    if mode.tcp() {
        let addr = config::listen_addr()?;
        let listener = tokio::net::TcpListener::bind(addr).await?;
        let local = listener.local_addr()?;
        tracing::info!(roots = ?node.policy().roots(), "ember node listening on http://{local}");
        if let Some(dir) = &state_dir {
            // How ember-term and the VS Code companion on this computer find us.
            if let Err(e) = LocalEndpoint::for_addr(local, &token).write(dir) {
                tracing::warn!("could not write {}: {e}", dir.join(config::LOCAL_ENDPOINT_FILE).display());
            }
        }
        servers.push(Box::pin(api::serve(listener, node.clone())));
    }

    let bound;
    // Every node is on the transport (FR-X9h): it takes work only from its enrolled server.
    {
        let dir = state_dir.clone().ok_or_else(|| {
            anyhow::anyhow!("{} needs a state dir for its key (EMBER_NODE_STATE_DIR or HOME)", transport::ENABLE_ENV)
        })?;
        let t = transport::bind(&dir).await?;
        let allowed = transport::allowed_peers(Some(&dir))?;
        if allowed.is_empty() {
            tracing::warn!(
                "no allowed peers: every transport connection will be refused. Add the ember server's                  peer id to {} or {}",
                transport::allowed_peers_file(&dir).display(),
                transport::ALLOWED_PEERS_ENV
            );
        }
        let gate = PeerGate::allow_list(allowed.iter().copied());
        let allow_servers = hub::allow_servers_from_env();
        if let Some(reg) = hub::active_registration(&dir)? {
            tracing::info!(hub = %reg.hub_url, name = %reg.device.name, "registered with the hub");
        } else if hub::registration_file(&dir).load()?.is_some() {
            tracing::error!("the hub removed this node; it is not published there (ember-node hub status)");
        }
        // Give the endpoint a moment to reach its relay, so the printed address includes it.
        t.wait_online(Duration::from_secs(5)).await;
        let addr = t.local_addr();
        // Printed (not only logged) so it can be pasted into the server's computer registration.
        println!("ember node peer id: {}", t.peer_id());
        println!("ember node peer addr: {}", serde_json::to_string(&addr)?);
        tracing::info!(
            peer = %t.peer_id(),
            service = ember_network::node_proto::NODE_SERVICE,
            allowed = allowed.len(),
            "ember node serving over the transport"
        );
        // The hub registration: noticing removal, and (opt-in) admitting the account's servers.
        #[allow(unused_variables, unused_mut)]
        let mut watch = Some(hub::spawn_watch(&dir, t.clone(), gate.clone(), allowed.clone(), allow_servers, hub::WATCH_PERIOD));
        #[cfg(unix)]
        {
            // SIGHUP re-reads the allow-list; peers no longer listed are disconnected (FR-N3).
            // It also picks up a registration made since start (`ember-node hub register`).
            let gate = gate.clone();
            let dir = dir.clone();
            let t = t.clone();
            tokio::spawn(async move {
                use tokio::signal::unix::{signal, SignalKind};
                let Ok(mut hup) = signal(SignalKind::hangup()) else { return };
                while hup.recv().await.is_some() {
                    match transport::allowed_peers(Some(&dir)) {
                        Ok(list) => {
                            let n = list.len();
                            let closed = gate.set_allowed(list.iter().copied());
                            tracing::info!(allowed = n, closed, "reloaded allowed peers");
                            if let Ok(Some(reg)) = hub::active_registration(&dir) {
                                if let Err(e) = hub::apply_registration(&t, &dir, &reg).await {
                                    tracing::warn!("could not apply the hub registration: {e:#}");
                                }
                                if let Some(old) = watch.take() {
                                    old.abort();
                                }
                                watch = Some(hub::spawn_watch(&dir, t.clone(), gate.clone(), list, allow_servers, hub::WATCH_PERIOD));
                            }
                        }
                        Err(e) => tracing::warn!("could not reload allowed peers: {e:#}"),
                    }
                }
            });
        }
        // The work receiver (FR-X9a), beside the HTTP routes of the groups that have not moved.
        let taking_work = ember_node::work::serve(&t, node.clone(), gate.clone())?;
        servers.push(Box::pin(async move {
            taking_work.await;
            Ok(())
        }));
        servers.push(Box::pin(transport::serve(&t, node.clone(), gate)?));
        bound = Some(t);
    }

    let served = tokio::select! {
        (result, _, _) = futures::future::select_all(servers) => Some(result),
        _ = shutdown_signal() => None,
    };
    if served.is_none() {
        // Graceful stop: save every running terminal's screen so a re-adopting node (the
        // PTY keepers hold the processes) restores scrollback and screen.
        tracing::info!("shutting down; saving terminal snapshots");
        let terms = node.terms().clone();
        tokio::task::spawn_blocking(move || terms.shutdown()).await?;
    }
    if let Some(t) = bound {
        t.close().await;
    }
    served.unwrap_or(Ok(()))?;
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
