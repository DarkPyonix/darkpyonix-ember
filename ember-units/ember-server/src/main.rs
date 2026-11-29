use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use ember_server::accounts::Accounts;
use ember_server::agents::antigravity::{self, AntigravityAdapter, HookBroker};
use ember_server::agents::claude_code::ClaudeCodeAdapter;
use ember_server::agents::codex::CodexAdapter;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::acp::{self, AcpAdapter};
use ember_server::a2a::{A2a, A2aConfig, A2aStore};
use ember_server::agents::AgentAdapter;
use ember_server::browser::{agent as browser_agent, BrowserConfig, BrowserManager};
use ember_server::computers::{self, Computers, Registry};
use ember_server::devices::{self, Devices};
use ember_server::hub::ServerHub;
use ember_network::transport::Transport;
use ember_server::transport::{self as server_transport, ServerTransport};
use ember_server::mcp::McpRegistry;
use ember_server::schedules::{Scheduler, SystemClock};
use ember_server::session::Sessions;
use ember_server::store::Store;

/// Configuration from the environment.
/// - `EMBER_DATA_DIR`: where `ember.db`, `secret.key` and `accounts/` live (default `~/.ember`)
/// - `EMBER_LISTEN`: listen address (default `127.0.0.1:8740`)
/// - `EMBER_ALLOWED_HOSTS`: extra host names accepted in `Host` (comma-separated, FR-S10); the
///   token is in `<data dir>/server-token` (FR-S9); `ember-server rotate-token` replaces it and
///   exits, and `POST /api/server-token/rotate` does the same on a running server (#369)
/// - Owner presence (FR-S12, #784): owner routes also need the in-memory owner key, claimed over
///   `<data dir>/owner.sock` (Windows: the named pipe `\\.\pipe\ember-owner-<hash>`, #815) by
///   the app or by `ember-server owner <verb>` (a terminal only). The default mode is enforce:
///   a call without a key is refused with 403, on Windows too (#784).
///   `EMBER_OWNER_PRESENCE=warn` logs and serves it instead;
///   `EMBER_OWNER_CONFIRM=off` grants a claim without the console code (best effort)
/// - `EMBER_IDLE_SECS`: release an agent process after this long without activity (default 300)
/// - `EMBER_CLAUDE_BIN`: the Claude Code CLI (default `claude` on `PATH`)
/// - `EMBER_CODEX_BIN`: the Codex CLI (default `codex` on `PATH`)
/// - `EMBER_AGY_BIN`: the Antigravity CLI (default `agy` on `PATH`). Its sessions keep a private
///   configuration folder each under `<data dir>-runtime/agy/` (FR-A11). A version other than the tested one runs
///   read-only (INTENT D14); `EMBER_AGY_SANDBOX=1` adds agy's `--sandbox` (off by default)
/// - `EMBER_AGENT_SANDBOX=off`: start agents without the OS sandbox that hides the data dir
///   (FR-A11; macOS `sandbox-exec`, Linux `bwrap`, used when found and working)
/// - `EMBER_SCRIPTED_AGENT=1`: also offer the test agent (development only)
/// - `EMBER_DEMO_DATA=1`: add a demo ChatGPT plan account with 14 days of usage (screenshots only)
/// - `EMBER_ACP_AGENTS`: Agent Client Protocol agents to offer, as JSON: a list of preset names
///   (`["omp"]`) and/or objects `{"name", "command", "args", "model_args", "instructions_args",
///   "version_args", "env"}`; `EMBER_ACP_AGENTS_FILE` reads the same JSON from a file. Presets:
///   `omp` (`omp acp`; `EMBER_OMP_BIN` picks the binary) and `gemini` (`gemini --acp`, API key or
///   Enterprise only; `EMBER_GEMINI_BIN` picks the binary). Both are opt-in. See `agents::acp`.
/// - `EMBER_CHROME_BIN`: the browser for remote browsing (default: found on the machine)
/// - `EMBER_BROWSER_MCP`: `chrome-devtools`, `playwright` or `off` (default): give agents the
///   project's browser as an MCP server, run with `npx`/`bunx` (`EMBER_BROWSER_MCP_RUNNER`)
/// - `EMBER_IDE_COMPUTERS`, `EMBER_PUBLIC_URL`: "Open IDE" details per computer (Gateway SSH
///   host, OS, server URL; see `api::ide::IdeConfig`). `EMBER_IDE_URL` is no longer read: the
///   VS Code target goes through the relay (D55)
/// - `EMBER_AGENT_URL`: the server URL given to agents for A2A (default derived from
///   `EMBER_LISTEN`, with an unspecified address replaced by loopback)
/// - `EMBER_A2A=0`: agent-to-agent messaging starts off until a user turns it on
/// - `EMBER_A2A_TOKEN_IDLE_SECS` (default 86400), `EMBER_A2A_TOKEN_MAX_SECS` (default 604800),
///   `EMBER_A2A_TOKEN_CHECK_SECS` (default 60): lifetimes of an agent's A2A runtime token
///   (FR-T2a). A live agent run refreshes its token every check, so the idle lifetime ends only
///   a token no live run holds; past the absolute lifetime an idle run is released and its next
///   start mints a fresh token, while a run mid-turn keeps its token until the turn ends
/// - `EMBER_EXEC_BIN`: the `ember-exec` shim for Claude Code on other computers (default: next
///   to this executable)
/// - `EMBER_MOUNT`: `auto` (default), `nfs`, `fuse` or `off`. Mounts a Claude Code session's
///   project directory from its computer at the same path (needs the `mount-nfs` / `mount-fuse`
///   build feature); `EMBER_MOUNT_SHADOW=1` allows mounting over a non-empty local directory,
///   `EMBER_MOUNT_TTL_MS` sets the attribute cache lifetime (default 1000)
/// - `EMBER_HOSTED=1`: this server is a hosted service, not self-hosted; Sign in with ChatGPT
///   (FR-U4) is then off, since OpenAI allows plan usage only for locally hosted apps
/// - `EMBER_CHATGPT_REDIRECT_PORT`: port of the `http://127.0.0.1:<port>/auth/callback` sign-in
///   redirect (default: the `EMBER_LISTEN` port)
/// - `EMBER_TRANSPORT=1`: bind the peer-to-peer transport (key in `<data dir>/transport.key`;
///   peer id and address printed at start). Computers can then be registered by peer, and the
///   API is also served on transport service `ember-server` to allowed devices (FR-N3,
///   `/api/devices`, managed on the TCP listener only)
/// - `EMBER_RELAY_URL`: relay server(s) for the transport (overrides the hub's relay)
/// - `EMBER_TRANSPORT_LISTEN`: fixed `ip:port` the transport binds (letify: its TCP listener;
///   the QUIC backend: its UDP socket; unset: a random port). It is the device-key gated transport door, so
///   `0.0.0.0:<port>` is fine (D37 covers the HTTP listeners). A bad value is a startup error.
///   When set, the server also prints `ember server device address: <peer id>@<host>:<port>`
///   for the app (FR-N9, #863)
/// - `EMBER_SERVER_RELAY_PORT`: letify relay TCP and QAD UDP port (default 7443). With the relay
///   role on, the server prints `ember server device address: <peer id> relay
///   letify://<peer id>@<host>:<port>`: a device with only that line reaches the server through
///   this TCP port, the one port to forward (FR-N9, #898)
/// - `EMBER_SERVER_RELAY=off`: disable the automatic letify relay and QAD roles
/// - `EMBER_LETIFY_RELAY_LISTEN`, `EMBER_LETIFY_QAD_LISTEN`: override role addresses
/// - `EMBER_HUB_URL`: the darkpyonix.dev hub (default `https://api.darkpyonix.dev`; `off` disables).
///   With the transport on, the server can register to the user's GitHub account there
///   (`POST /api/hub/link`, local only), then publishes its address and resolves computers
///   through the hub's directory and uses its relay (FR-N2). `EMBER_HUB_RELAY_URL` overrides
///   the relay derived from the hub URL; `EMBER_HUB_SYNC_DEVICES=1` keeps the devices
///   allow-list in sync with the account's devices
/// - `EMBER_GUEST_LISTEN`: the guest door (FR-T14), off when unset: a second listener that serves
///   only the guest routes and `/join`, never the owner API. `EMBER_GUEST_LISTEN_ALLOW_REMOTE=1`
///   is required for a non-loopback address; `EMBER_GUEST_ALLOWED_HOSTS` and
///   `EMBER_GUEST_PUBLIC_URL` name the hosts guests use. See `guest_door`.
///
/// `ember-server __keep-pty …` is the local node's PTY keeper (FR-P6): dispatched before any
/// runtime or logging starts, as in `ember-node`, so a keeper holds one fd and little memory.
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(ember_platform::pty::KEEPER_SUBCOMMAND) {
        std::process::exit(ember_platform::pty::keeper_main(&args[2..]));
    }
    serve_main()
}

#[tokio::main]
async fn serve_main() -> anyhow::Result<()> {
    let started = std::time::SystemTime::now();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();
    // Private MCP config files left by a crashed run hold env values such as runtime tokens.
    ember_server::agents::claude_code::cleanup_stale_mcp_files(&std::env::temp_dir(), started);

    // Keys in the OS keystore where available (FR-S13, EMBER_KEYSTORE=file|os|auto).
    ember_network::node_proto::keystore::install_from_env()?;

    // `EMBER_DATA_DIR`, else `<HOME or USERPROFILE>/.ember`: the folder the app looks in (#1042).
    let data_dir = ember_server::runtime_dir::data_dir_from_vars(|name| std::env::var_os(name));
    std::fs::create_dir_all(&data_dir)?;
    // `ember-server rotate-token` (#369): replace `<data dir>/server-token` and exit. A running
    // server takes the new token on the next request that presents it; the old one gets 401.
    if std::env::args().nth(1).as_deref() == Some("rotate-token") {
        ember_server::auth::rotate_token(&data_dir)?;
        println!(
            "server token rotated: {} (clients on this computer re-read it)",
            ember_server::auth::token_path(&data_dir).display()
        );
        return Ok(());
    }
    // `ember-server owner <verb>` (FR-S12, #784): one owner route from a terminal, with a key
    // claimed over the running server's owner socket for this call only.
    if std::env::args().nth(1).as_deref() == Some("owner") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        return ember_server::owner::cli::run(&args, &data_dir).await;
    }
    let store = Arc::new(Store::open(&data_dir.join("ember.db"))?);
    // Agents never see the data dir or the OSE data root (FR-A11): OS sandbox where available,
    // Ember's own file handlers and Claude Code's deny rules otherwise.
    {
        let mut denied = vec![std::path::absolute(&data_dir).unwrap_or_else(|_| data_dir.clone())];
        if let Ok(ose) = ember_server::runtime_dir::ose_data_root_from(
            std::env::var_os("EMBER_OSE_DATA_DIR").map(PathBuf::from),
            Some(denied[0].clone()),
            None,
        ) {
            denied.push(std::path::absolute(&ose).unwrap_or(ose));
        }
        ember_server::sandbox::install(ember_server::sandbox::from_env(denied));
    }
    // Agents run under per-session shims and outlive this server (FR-S8, EMBER_SESSION_SHIM=off
    // keeps direct children). Stopping the server leaves the shims, and so the agents, running.
    let shim_runtime = match ember_server::agents::proc::find_shim_bin() {
        Some(bin) if ember_server::agents::proc::shim_enabled() => {
            let dir = data_dir.join("shims");
            ember_server::session_shim::private_dir(&dir)?;
            let rt = ember_server::agents::proc::ShimRuntime { bin, dir, store: store.clone() };
            ember_server::agents::proc::install_runtime(rt.clone());
            Some(rt)
        }
        _ => {
            tracing::warn!("session shims off; agents stop with the server");
            None
        }
    };
    // Demo only (#193): off unless EMBER_DEMO_DATA=1.
    ember_server::chatgpt::demo::seed(&store, std::env::var(ember_server::chatgpt::demo::ENV).ok().as_deref())?;
    // The statuses of sessions that were mid-turn are settled further down, by
    // `Sessions::recover_after_restart`, once the session manager and its hooks exist (FR-S8).
    // Repair the per-channel JSONL files against the store before any router serves (FR-T16).
    // It only logs: a problem here never stops the start. It uses its own JsonlLog and shares no lock
    // with the routers' instances, so it must stay synchronous and ahead of every router.
    ember_server::channels::jsonl::JsonlLog::new(&data_dir).recover(&store);

    // Always offered; detection reports a missing binary as not installed (FR-A6).
    // Antigravity's tool approvals arrive over HTTP from its PreToolUse hook (FR-A5).
    let agy_hooks = HookBroker::new();
    let mut adapters: Vec<Arc<dyn AgentAdapter>> = vec![
        Arc::new(ClaudeCodeAdapter::from_env()),
        Arc::new(CodexAdapter::from_env()),
        Arc::new(AntigravityAdapter::from_env(&data_dir, agy_hooks.clone())),
    ];
    if std::env::var("EMBER_SCRIPTED_AGENT").as_deref() == Ok("1") {
        adapters.push(Arc::new(ScriptedAdapter));
    }
    // Configured ACP agents (FR-A2); registering them makes their names valid agent kinds.
    for config in acp::configs_from_env()? {
        tracing::info!(agent = %config.name, command = %config.command.display(), "ACP agent configured");
        adapters.push(Arc::new(AcpAdapter::new(config)?));
    }
    let accounts = Accounts::open(store.clone(), &data_dir)?;
    // Devices allowed over the transport (FR-N3); the table feeds the transport's gate.
    let devices = Devices::open(store.clone())?;
    // The darkpyonix.dev hub (FR-N2): only with the transport, and unless turned off.
    let hub_config = if server_transport::enabled_from_env() { ember_network::hub::HubConfig::from_env() } else { None };
    let hub = match &hub_config {
        Some(cfg) => Some(ServerHub::new(
            cfg.clone(),
            store.clone(),
            accounts.clone(),
            server_transport::load_key(&data_dir)?,
            devices.clone(),
        )),
        None => None,
    };
    // The server's identity for the enrol flow (FR-C2j, #541): its transport key, loaded (and
    // created on first use) whether or not the transport is on, so the minted command always
    // pins the server and the redeem answer always proves it. A key that cannot be loaded with
    // the transport off is not fatal: enrol then runs without a pin, as before.
    let transport_on = server_transport::enabled_from_env();
    let mut server_key: Option<ember_network::transport::SecretKey> = None;
    if !transport_on {
        match server_transport::load_key(&data_dir) {
            Ok(k) => server_key = Some(k),
            Err(e) => tracing::warn!("no server identity key, enrol commands carry no --server-fingerprint: {e}"),
        }
    }
    // The peer-to-peer transport (FR-N1), opt-in.
    let net = if transport_on {
        let key = server_transport::load_key(&data_dir)?;
        server_key = Some(key.clone());
        let registered = hub.as_ref().is_some_and(|h| h.is_registered());
        // The resolve token (`dpr_`) goes in the directory resolver's URL; a registration from
        // before the hub issued them gets one now.
        let token = match &hub {
            Some(h) if registered => h.ensure_resolve_token().await,
            _ => None,
        };
        // The hub's relay and directory from its `/config` (derived when it has none). Asked
        // only when the hub will be used now, so an unregistered server does not contact it.
        let hub_config = match &hub {
            Some(h) if registered || ember_network::hub::HubConfig::explicitly_enabled() => Some(h.discover().await),
            Some(h) => Some(h.config()),
            None => hub_config,
        };
        // The device token, for the hub's batched pkarr watch (header only, never a URL).
        let device_token = match &hub {
            Some(h) if registered => h.registration().ok().flatten().and_then(|r| r.active_token()),
            _ => None,
        };
        // A bad EMBER_TRANSPORT_LISTEN stops the start here (#863).
        let listen = server_transport::listen_from_env()?;
        let cfg = server_transport::config_with_hub(key, hub_config.as_ref(), registered, token, device_token)?;
        let relay_role = server_transport::runs_relay_role(&cfg);
        let t = Transport::bind(cfg).await?;
        if let Some(h) = &hub {
            h.attach_transport(t.clone());
            let _watch = h.spawn_watch(ember_server::hub::WATCH_PERIOD);
            // A link that was waiting for approval when the server stopped.
            match h.resume_link().await {
                Ok(Some(p)) => tracing::info!(user_code = %p.user_code, "resumed the pending hub link"),
                Ok(None) => {}
                Err(e) => tracing::warn!("could not resume the pending hub link: {e}"),
            }
            let st = h.status()?;
            match (&st.device, st.revoked) {
                (Some(d), false) => tracing::info!(hub = %st.hub_url, name = %d.name, "registered with the hub"),
                (Some(_), true) => tracing::warn!(hub = %st.hub_url, "the hub removed this server; register again with a new key"),
                (None, _) => tracing::info!(hub = %st.hub_url, "not registered with the hub (POST /api/hub/link)"),
            }
        }
        t.wait_online(std::time::Duration::from_secs(5)).await;
        // Printed (not only logged): the peer id goes into each node's allowed peers.
        println!("ember server peer id: {}", t.peer_id());
        println!("ember server peer addr: {}", serde_json::to_string(&t.local_addr())?);
        // The address a device keeps across restarts: this server's relay (#898), and with a fixed
        // transport port the direct address too (#863).
        if let Some(line) = server_transport::device_line(listen, relay_role, &t.local_addr()) {
            println!("{line}");
        }
        Some(ServerTransport::new(t))
    } else {
        None
    };
    let dialer = net.as_ref().map(|n| n.dialer.clone());
    // Computers and switching (FR-X1–FR-X3, FR-S7 v0); tables live in the main store.
    let computer_registry = Registry::new(store.clone());
    let browser_egress_store: Arc<dyn ember_server::browser::EgressStore> = store.clone();
    let store_for_mcp = store.clone();
    let store_for_channels = store.clone();
    let store_for_guest = store.clone();
    let store_for_editor = store.clone();
    // One `Enrol` for the whole process: the owner's routes (mint, confirm, deny) and the enrol door
    // (redeem, poll, from step C3a) share its failure windows and its pending-token map, which live per instance.
    let enrol = computers::enrol::Enrol::with_server_key(store.clone(), server_key, transport_on);
    let sessions = Sessions::new(store, adapters);
    // Per-harness memory limits stored by the settings API (FR-L20, FR-S8).
    sessions.load_settings();
    accounts.install(&sessions);
    ember_server::members::install(&sessions);
    let shim = computers::find_shim();
    if shim.is_none() {
        tracing::warn!("ember-exec not found; Claude Code sessions cannot run on other computers");
    }
    let computers = Computers::with_transport(
        computer_registry,
        computers::connector(dialer.clone()),
        shim,
        dialer.clone(),
    );
    // The ember-exec shim's bridge socket lives in the runtime dir (FR-X9i, FR-A11).
    computers.set_runtime_dir(ember_server::runtime_dir::runtime_dir(&data_dir));
    // The local computer's terminals outlive this process (FR-P6): records and PTY keepers in
    // `<data dir>/local-node`; a restart re-adopts them. EMBER_NODE_KEEP_PTY=0 turns it off.
    // The local computer is this binary's own node, handed to the server (SPEC FR-D1 process
    // structure, the one exception).
    #[cfg(feature = "local-node")]
    let local_node_options = local_node::LocalNodeOptions::from_env(&data_dir);
    #[cfg(feature = "local-node")]
    {
        let opts = local_node_options.clone();
        computers.set_local_start(std::sync::Arc::new(move || {
            let node: std::sync::Arc<dyn computers::LocalComputer> = std::sync::Arc::new(local_node::LocalNode::start_with(&opts)?);
            Ok(node)
        }));
        if local_node_options.has_records() {
            match computers.start_local() {
                Ok(_) => tracing::info!("local node resumed the terminals of the previous run"),
                Err(e) => tracing::warn!("local node could not resume terminals: {e}"),
            }
        }
    }
    // Claude Code's file tools on other computers (EMBER_MOUNT=off|nfs|fuse|auto).
    // Opened like every other node client, so computers registered by peer mount too.
    if let Some(mounts) = computers::mount::ProjectMounts::from_env(computers.node_fs()) {
        if let Err(e) = computers.enable_mounts(mounts) {
            tracing::warn!("project mount disabled: {e:#}");
        }
    } else {
        tracing::info!("project mount off; Claude Code file tools stay on this server");
    }
    computers.install(&sessions);
    // The agent CLI's own API traffic leaves through the session's current computer (FR-X6).
    // EMBER_AGENT_EGRESS=off keeps it on this server.
    if std::env::var("EMBER_AGENT_EGRESS").map(|v| v != "off").unwrap_or(true) {
        let (c, d) = (computers.clone(), dialer.clone());
        let route: ember_server::egress_proxy::Route = Arc::new(move |sid| {
            match c.registry().session_computer(sid)? {
                Some(sc) if sc.computer_id != computers::LOCAL => {
                    let comp = c
                        .registry()
                        .get(&sc.computer_id)?
                        .ok_or_else(|| anyhow::anyhow!("computer {} is gone", sc.computer_id))?;
                    Ok(Some(computers::node_client(&comp, d.as_ref())?))
                }
                _ => Ok(None),
            }
        });
        let egress = ember_server::egress_proxy::SessionEgress::new(route);
        sessions.add_start_hook(egress.clone().start_hook());
        sessions.add_end_hook(egress.end_hook());
    }

    // FR-S10 listen guard: a non-loopback EMBER_LISTEN needs EMBER_ALLOW_NON_LOOPBACK_LISTEN=1.
    let addr: SocketAddr = ember_server::auth::parse_listen(std::env::var("EMBER_LISTEN").ok().as_deref())
        .map_err(|e| anyhow::anyhow!(e))?;
    let allow = std::env::var(ember_server::auth::ALLOW_NON_LOOPBACK_LISTEN).ok();
    if ember_server::auth::check_listen(addr, allow.as_deref()).map_err(|e| anyhow::anyhow!(e))?
        == ember_server::auth::ListenCheck::NonLoopbackAllowed
    {
        tracing::warn!(
            "EMBER_LISTEN={addr} is reachable from that network over plain HTTP; the server token travels in clear. Prefer the transport (EMBER_TRANSPORT=1) for remote devices."
        );
    }
    // The guest door (FR-T14): off unless EMBER_GUEST_LISTEN is set. A bad value is a startup error.
    let guest_door = ember_server::guest_door::GuestDoor::from_env(addr)?;
    // The enrol door (FR-C2e): off unless EMBER_ENROL_LISTEN is set. A bad value, or an address
    // that clashes with the owner's or the guest door's, is a startup error.
    let enrol_door = ember_server::enrol_door::EnrolDoor::from_env(addr, guest_door.as_ref().map(|d| d.listen))?;
    // The URL the enrol command prints is the DOOR's (EMBER_ENROL_PUBLIC_URL, else its specific
    // listen address), never the owner API address: that port serves no /enrol/redeem (FR-C1).
    let enrol_door_url = ember_server::enrol_door::EnrolDoor::door_url(enrol_door.as_ref());
    // This server as seen from this machine (an unspecified address replaced by loopback).
    let local_url = {
        let mut local = addr;
        if local.ip().is_unspecified() {
            local.set_ip(if addr.is_ipv4() {
                std::net::Ipv4Addr::LOCALHOST.into()
            } else {
                std::net::Ipv6Addr::LOCALHOST.into()
            });
        }
        format!("http://{local}")
    };
    // Antigravity's hook runs on this machine and calls the local listener.
    agy_hooks.set_base_url(&local_url);
    let agent_url = std::env::var("EMBER_AGENT_URL").unwrap_or_else(|_| local_url.clone());
    let mut a2a_config = A2aConfig::new(agent_url);
    a2a_config.cli_path = A2aConfig::cli_next_to_current_exe();
    a2a_config.enabled_by_default =
        !matches!(std::env::var("EMBER_A2A").as_deref(), Ok("0" | "off"));
    if a2a_config.cli_path.is_none() {
        tracing::warn!("ember-a2a not found next to the server binary; agents cannot use A2A");
    }
    let a2a = A2a::new(sessions.clone(), A2aStore::open(&data_dir.join("ember.db"))?, a2a_config);
    // `team spawn --computer` (FR-T7) moves the new teammate like a user's switch (FR-X3).
    {
        let (computers, sessions) = (computers.clone(), sessions.clone());
        a2a.set_computer_setter(Arc::new(move |session_id: String, computer_id: String| {
            let (computers, sessions) = (computers.clone(), sessions.clone());
            Box::pin(async move {
                computers.switch(&sessions, &session_id, &computer_id).await.map_err(|e| e.to_string())?;
                // Designated too, so the D20 fallback moves the teammate to the main server
                // when that computer stops answering, and back (FR-T7, #82).
                computers.designate(&session_id, Some(&computer_id)).map_err(|e| e.to_string())
            }) as futures::future::BoxFuture<'static, Result<(), String>>
        }));
    }
    // `team spawn --computer` refuses a computer without the leader's directory (FR-T7, #82).
    {
        let computers = computers.clone();
        a2a.set_dir_checker(Arc::new(move |computer_id: String, path: String| {
            let computers = computers.clone();
            Box::pin(async move {
                let node = computers.client(&computer_id).map_err(|e| e.to_string())?;
                match node.stat(&path).await {
                    Ok(st) if st.kind == ember_network::node_proto::FileKind::Dir => Ok(()),
                    Ok(_) => Err(format!("{path} on computer {computer_id} is not a directory")),
                    Err(e) => Err(format!("computer {computer_id} has no directory {path} ({e})")),
                }
            }) as futures::future::BoxFuture<'static, Result<(), String>>
        }));
    }
    // Team views show where each member runs, and a teammate's move reaches its leader (#82).
    {
        let c = computers.clone();
        a2a.set_placement_lookup(Arc::new(move |session_id: &str| c.placement(session_id)));
        // FR-T8 reports name the computer and the account label, never the account id (#82 P3).
        let (c, s, acc) = (computers.clone(), sessions.clone(), accounts.clone());
        a2a.set_report_context(Arc::new(move |rec: &ember_server::store::SessionRecord| {
            ember_server::a2a::report::TurnContext {
                computer: c.current(&s, &rec.id).ok().map(|cur| cur.computer.name),
                account_label: rec.account_id.as_deref().and_then(|id| acc.get(id).ok().flatten()).map(|a| a.label),
            }
        }));
        let weak = Arc::downgrade(&a2a);
        computers.on_move(Arc::new(move |out: &computers::SwitchOutcome, fell_back: bool| {
            let Some(a2a) = weak.upgrade() else { return };
            let (sid, from, to) = (out.session_id.clone(), out.previous.name.clone(), out.computer.name.clone());
            tokio::spawn(async move { a2a.teammate_moved(&sid, &from, &to, fell_back).await });
        }));
    }

    let idle = std::time::Duration::from_secs(
        std::env::var("EMBER_IDLE_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(300),
    );
    {
        let sessions = sessions.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
            loop {
                tick.tick().await;
                for id in sessions.reap_idle(idle).await {
                    tracing::info!(session = %id, "released idle agent");
                }
            }
        });
    }

    // Remote browser (SPEC §R). Agents run on this machine, so they reach the CDP relay on loopback.
    // Each project's egress choice is persisted; a computer egress goes through that computer's
    // node via a loopback SOCKS5 listener (FR-R1).
    let browsers = BrowserManager::with_egress(
        BrowserConfig::from_env(&data_dir),
        Some(browser_egress_store),
        Some(computers.clone() as Arc<dyn ember_server::browser::EgressResolver>),
    );
    match &browsers.config().chrome {
        Some(p) => tracing::info!("remote browser: {}", p.display()),
        None => tracing::warn!("remote browser unavailable: no Chrome/Chromium found (EMBER_CHROME_BIN)"),
    }
    match browser_agent::from_env() {
        Some((mcp, runner)) => {
            tracing::info!("agents get the project browser via {mcp:?} MCP ({runner:?})");
            sessions.add_start_config_hook(browser_agent::start_config_hook(
                format!("http://127.0.0.1:{}", addr.port()),
                mcp,
                runner,
            ));
        }
        None => tracing::info!("agents get no browser MCP server (EMBER_BROWSER_MCP is off)"),
    }
    // The central MCP registry (FR-A7): after the browser hook, so its server keeps its name.
    let mcp = McpRegistry::open(store_for_mcp.clone(), &data_dir)?;
    mcp.install(&sessions);

    // Sign in with ChatGPT (FR-U4): self-hosted only; the loopback callback is served below.
    let chatgpt = ember_server::chatgpt::ChatGpt::new(
        accounts.clone(),
        ember_server::chatgpt::ChatGptConfig::from_env(addr.port()),
    )?;
    if !chatgpt.config().enabled {
        tracing::info!("Sign in with ChatGPT is off: EMBER_HOSTED is set");
    } else if !addr.ip().is_loopback() && !addr.ip().is_unspecified() {
        tracing::warn!(
            "ChatGPT sign-in redirects to {}, but the server listens on {addr}; paste the final \
             URL into POST /api/chatgpt/signin/complete",
            chatgpt.config().redirect_uri()
        );
    }

    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("ember server listening on http://{addr}");
    // Bound before the owner server starts serving, so a bind failure aborts the start.
    let guest_listener = match &guest_door {
        Some(d) => {
            let l = d.bind().await.map_err(|e| anyhow::anyhow!("guest door: cannot bind {}: {e}", d.listen))?;
            if d.is_remote() {
                tracing::warn!(
                    "guest door on {} is reachable from that network (EMBER_GUEST_LISTEN_ALLOW_REMOTE=1); it \
                     speaks plain HTTP and anyone with an invite link can join a channel; put TLS in \
                     front of it",
                    d.listen
                );
            } else {
                tracing::info!("guest door on {} (loopback)", d.listen);
            }
            Some(l)
        }
        None => None,
    };
    // Bound before the owner server starts serving, so a bind failure aborts the start.
    let enrol_listener = match &enrol_door {
        Some(d) => {
            let l = d.bind().await.map_err(|e| anyhow::anyhow!("enrol door: cannot bind {}: {e}", d.listen))?;
            // An auto-closing door (#539) is bound here only to fail the start on a bad address;
            // it is released at once and bound again by the first mint.
            let l = if d.auto_close {
                drop(l);
                tracing::info!("enrol door on {} stays closed until a code is minted (EMBER_ENROL_AUTO_CLOSE=0 keeps it open)", d.listen);
                None
            } else {
                Some(l)
            };
            if d.is_remote() {
                tracing::warn!(
                    "enrol door on {} is reachable from that network (EMBER_ENROL_LISTEN_ALLOW_REMOTE=1); it \
                     speaks plain HTTP, so an enrol code and the poll secret cross the network in clear \
                     (the credential itself is sealed to the node); put TLS in front of it",
                    d.listen
                );
            } else {
                tracing::info!("enrol door on {} (loopback)", d.listen);
            }
            l
        }
        None => None,
    };
    // FR-S8 startup order: first rejoin the sessions whose agent outlived the previous server
    // or start their drain, only then mark idle the mid-turn sessions with no surviving agent.
    // It runs here because a rejoin needs every start hook above (accounts, members, computers,
    // egress, browser, MCP, A2A), and nothing may read a session status before it: the A2A
    // flush, the scheduler, the CI watcher, the transport and the local listener all start
    // below. Until then a session still reads as running although its agent is gone. A drain
    // runs in the background, so the start does not wait for an agent's turn; a draining
    // session stays running and refuses messages as busy until its drain ends.
    a2a.install_hooks();
    let recovery = sessions.recover_after_restart(shim_runtime.as_ref()).await?;
    // FR-T2a: only a rejoined or draining agent can still hold a runtime token.
    a2a.settle_tokens_after_restart(&recovery);
    // After binding, so agents woken by queued messages can reach the API.
    a2a.start();
    // Scheduled tasks (FR-A8): the first tick reports triggers missed while the server was down.
    let scheduler = Scheduler::new(sessions.clone(), Arc::new(SystemClock));
    {
        let (computers, sessions) = (computers.clone(), sessions.clone());
        let place = move |session_id: String,
                          computer_id: String|
              -> futures::future::BoxFuture<'static, anyhow::Result<()>> {
            let (computers, sessions) = (computers.clone(), sessions.clone());
            Box::pin(async move {
                computers
                    .switch(&sessions, &session_id, &computer_id)
                    .await
                    .map(|_| ())
                    .map_err(|e| anyhow::anyhow!("{e}"))
            })
        };
        scheduler.set_computer_placer(Arc::new(place));
    }
    let _scheduler_task = scheduler.start();
    // CI event routines (FR-L23): a failed workflow run of a project's repository starts them.
    let ci_watcher = ember_server::schedules::ci::CiWatcher::new(
        scheduler.clone(),
        Arc::new(ember_server::schedules::ci::NodeCiSource::new(sessions.clone(), computers.clone())),
    );
    let _ci_task = ci_watcher.start(ember_server::schedules::ci::CiWatcher::interval_from_env());
    // "Open IDE" takes its computers from the registry and the session's current computer
    // (FR-L7, FR-W4); EMBER_IDE_COMPUTERS stays as an override merged onto them.
    let ide = Arc::new(ember_server::api::ide::IdeConfig::from_env()?);
    // FR-P5 (#26): VS Code tasks run through `ember-term`, which finds the local node by its
    // `local.json`; the node starts now so the file names the running node. [provisional]
    #[cfg(feature = "local-node")]
    if local_node::find_ember_term_dir(std::env::var_os("EMBER_TERM_BIN"), std::env::current_exe().ok()).is_some()
        && local_node_options.state_dir.is_some()
    {
        if let Err(e) = computers.start_local() {
            tracing::warn!("local node did not start for ember-term: {e}");
        }
    }
    // FR-W7, FR-W7a (D56): the editor settings, applied to each computer through its manager; the
    // local computer through the manager above, in this process.
    let editor_settings = Arc::new(
        ember_server::editor_settings::EditorSettingsService::new(store_for_editor, computers.clone()),
    );
    // FR-W7a: a computer registered or enrolled from now on gets its effective settings at once.
    editor_settings.apply_on_registration();
    let transfers = ember_server::transfers::TransferManager::new(
        &data_dir,
        Some(devices.clone()),
        Some(computers.clone()),
    );
    transfers.publish_updates_to(sessions.clone());
    // The guest router is built only when the door is on, wrapped only by the door's guards, and
    // never merged into `app` (not under auth::protect either).
    let guest_app = guest_door.as_ref().map(|d| {
        d.wrap_limited(
            ember_server::channels::guest::guest_router_with_a2a(
                store_for_guest.clone(),
                sessions.clone(),
                &data_dir,
                a2a.clone(),
            ),
            d.limits(),
        )
    });
    // The enrol door's router is built only when the door is on, wrapped only by the door's
    // guards, and never merged into `app` or `local_app` (not under auth::protect either).
    let enrol_gate = enrol_door
        .as_ref()
        .filter(|d| d.auto_close)
        .map(|d| ember_server::enrol_door::DoorGate::new(d.clone(), enrol.clone()));
    let enrol_app = enrol_door.as_ref().filter(|d| !d.auto_close).map(|d| d.app(enrol.clone()));
    let app = ember_server::api::router(sessions.clone())
        .merge(computers::api::router(computers.clone(), sessions.clone()))
        .merge(computers::terms::router(computers.clone()))
        .merge(computers::metrics::router(computers.clone()))
        .merge(computers::fs::router(computers.clone()))
        .merge(computers::transfers::router(computers.clone()))
        .merge(computers::ports::router(computers.clone()))
        .merge(ember_server::api::harnesses::router(sessions.clone(), computers.clone()))
        .merge(ember_server::api::git::router(sessions.clone(), computers.clone()))
        .merge(ember_server::api::integrations::router(sessions.clone(), computers.clone()))
        .merge(ember_server::api::ide::router_with_computers(sessions.clone(), ide, computers.clone()))
        .merge(ember_server::api::ide_extensions::router(computers.clone()))
        .merge(ember_server::editor_settings::router(editor_settings))
        .merge(ember_server::schedules::api::agent_router(scheduler.clone(), a2a.clone()))
        .merge(ember_server::schedules::api::router(scheduler))
        .merge(ember_server::mcp::api::router(mcp))
        .merge(ember_server::channels::api::router_with_a2a_door(store_for_channels, sessions.clone(), &data_dir, a2a.clone(), guest_door.clone()))
        .merge(ember_server::a2a::api::router(a2a))
        .merge(ember_server::accounts::api::router(accounts))
        .merge(ember_server::chatgpt::api::router(chatgpt))
        .merge(ember_server::browser::api::router(browsers.clone()))
        .merge(ember_server::hub::api::router(hub.clone(), computers.clone()))
        .merge(ember_server::transfers::router(transfers));
    // Over the transport: the same API to allowed devices, without device management.
    let transport_task = match &net {
        Some(n) => {
            let serve = server_transport::serve_scoped(&n.transport, app.clone(), devices.clone())?;
            tracing::info!(
                peer = %n.transport.peer_id(),
                service = server_transport::SERVER_SERVICE,
                devices = devices.list()?.len(),
                "ember server serving over the transport"
            );
            Some(tokio::spawn(async move {
                if let Err(e) = serve.await {
                    tracing::error!("transport listener failed: {e}");
                }
            }))
        }
        None => None,
    };
    // Device management, the hub and Antigravity's approval hook are local only (TCP).
    let local_app = app
        .merge(devices::api::router(devices.clone()))
        .merge(antigravity::router(agy_hooks))
        .merge(ember_server::hub::api::admin_router(hub.clone(), computers.clone()))
        // FR-C1: minting an enrol code is an admin act, local and token-protected only. There is
        // no redeem route (docs/design/COMPUTERS.md, "Adding a computer with an enrol code").
        // FR-C2c: the owner's confirm and deny are on this router too, and so is the registrar
        // that adds the confirmed computer to the registry.
        .merge(computers::enrol::router_with_gate(
            enrol.clone(),
            enrol_door_url,
            Arc::new(
                computers::enrol::ComputersRegistrar::new(computers.clone())
                    .with_server_peer_id(enrol.server_peer_id().map(String::from)),
            ),
            enrol_gate.clone(),
        ));
    // FR-S12: the live owner keys, in memory only.
    let owner = ember_server::owner::Owner::from_env();
    if owner.presence() == ember_server::owner::Presence::Warn {
        tracing::warn!("owner presence is in warn mode: owner routes are served with the server token alone and logged (EMBER_OWNER_PRESENCE=enforce refuses them)");
    }
    // FR-S9, FR-S10: the token and the Origin/Host check on the local listener, every route.
    // The transport above serves `app` unwrapped: its callers passed the device gate (FR-N7).
    let local_app = {
        tracing::info!(
            "server token file: {} (send it as Authorization: Bearer)",
            ember_server::auth::token_path(&data_dir).display()
        );
        let mut hosts: Vec<String> = std::env::var("EMBER_ALLOWED_HOSTS")
            .unwrap_or_default()
            .split(',')
            .map(str::to_string)
            .collect();
        if let Ok(u) = std::env::var("EMBER_AGENT_URL") {
            if let Some((_, rest)) = u.split_once("://") {
                hosts.push(ember_server::api::origin::host_of(rest.split('/').next().unwrap_or("")));
            }
        }
        // The token file is followed, so `ember-server rotate-token` and
        // `POST /api/server-token/rotate` take effect without a restart (#369).
        let auth = ember_server::auth::ServerAuth::with_token_file(&data_dir, addr, hosts)?;
        let local_app = local_app.merge(ember_server::auth::rotate_router(auth.clone()));
        // FR-S12: owner routes also need the owner key. The transport door has the device scope.
        ember_server::auth::protect_with_owner(local_app, auth, owner.clone())
    };
    // FR-S12: the claim socket (unix) or claim pipe (Windows, #815). Without it no key can be
    // claimed: in enforce mode the owner routes of the local listener then stay closed; the rest
    // of the server works.
    #[cfg(any(unix, windows))]
    let _owner_door = {
        // The shim folder is scanned on every claim, shims left by an earlier server included.
        let cfg = ember_server::owner::door::DoorConfig::for_server(Some(data_dir.join("shims")));
        if cfg.confirm == ember_server::owner::Confirm::Off {
            tracing::warn!("EMBER_OWNER_CONFIRM=off: owner claims are not confirmed by the console code");
        }
        match ember_server::owner::door::OwnerDoor::bind(&data_dir, owner.clone(), cfg) {
            Ok(door) => {
                tracing::info!("owner door: {}", door.path().display());
                Some(door)
            }
            Err(e) => {
                tracing::error!("owner door could not be bound, no owner key can be claimed (in enforce mode owner routes stay closed): {e}");
                None
            }
        }
    };
    #[cfg(not(any(unix, windows)))]
    tracing::warn!("no owner door on this platform: owner presence stays in warn mode (FR-S12)");
    // The guest door stops with the owner server. Its failure never stops the owner server.
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let guest_task = match (guest_listener, guest_app) {
        (Some(listener), Some(app)) => {
            let mut stop = stop_rx.clone();
            Some(tokio::spawn(async move {
                let shutdown = async move {
                    let _ = stop.wait_for(|v| *v).await;
                };
                if let Err(e) = ember_server::guest_door::GuestDoor::serve(listener, app, shutdown).await {
                    tracing::error!("guest door failed and is closed: {e}");
                }
            }))
        }
        _ => None,
    };
    // The enrol door is its own task on the same stop watch. Its failure never stops the owner server.
    let enrol_task = match (enrol_listener, enrol_app) {
        (Some(listener), Some(app)) => {
            let mut stop = stop_rx.clone();
            Some(tokio::spawn(async move {
                let shutdown = async move {
                    let _ = stop.wait_for(|v| *v).await;
                };
                if let Err(e) = ember_server::enrol_door::EnrolDoor::serve(listener, app, shutdown).await {
                    tracing::error!("enrol door failed and is closed: {e}");
                }
            }))
        }
        _ => None,
    };
    // The auto-closing door's watch: it closes the door when no enrolment needs it, and at stop.
    let enrol_task = match (enrol_task, &enrol_gate) {
        (None, Some(gate)) => {
            let mut stop = stop_rx.clone();
            let gate = gate.clone();
            Some(tokio::spawn(async move {
                let shutdown = async move {
                    let _ = stop.wait_for(|v| *v).await;
                };
                gate.watch(ember_server::enrol_door::ENROL_GATE_CHECK_INTERVAL, shutdown).await;
            }))
        }
        (t, _) => t,
    };
    let computer_status = tokio::spawn({
        let computers = computers.clone();
        let sessions = sessions.clone();
        async move { computers::status_push::run(&computers, &sessions).await }
    });
    let served = axum::serve(listener, local_app).with_graceful_shutdown(shutdown_signal()).await;
    computer_status.abort();
    let _ = stop_tx.send(true);
    if let Some(mut task) = guest_task {
        if tokio::time::timeout(std::time::Duration::from_secs(5), &mut task).await.is_err() {
            task.abort();
        }
    }
    if let Some(mut task) = enrol_task {
        if tokio::time::timeout(std::time::Duration::from_secs(5), &mut task).await.is_err() {
            task.abort();
        }
    }
    served?;
    if let Some(task) = transport_task {
        task.abort();
    }
    if let Some(n) = &net {
        n.transport.close().await;
    }
    // Close browsers gracefully so their profiles (cookies, storage) are flushed (FR-R2).
    browsers.shutdown().await;
    // Unmount project directories served from other computers.
    computers.shutdown().await;
    Ok(())
}


async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};

        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// This machine's node, composed into the server binary: the one exception to FR-D1 (owner,
/// 2026-11-30, "이거만 예외로 허용"). Only this file names `ember_node`.
#[cfg(feature = "local-node")]
mod local_node {
    //! The in-process node of this machine, behind a loopback listener (FR-W4, #455).
    //!
    //! Terminal attach is a WebSocket through [`NodeClient`], which needs a real URL, so the
    //! in-process `oneshot` of `api/git.rs` cannot carry it. This starts ONE node for the server's own
    //! machine on `127.0.0.1:0`, the first time the local computer's terminals are used (a server that
    //! never opens one binds nothing). Dropping the value aborts the accept task and closes the port.
    //!
    //! Security: the listener is loopback only. Its Bearer token is 32 bytes from the OS random source
    //! (`getrandom`, 256 bits, 64 hex characters), held in memory and never logged. With a state dir
    //! it is also written to `<state dir>/local.json` (mode 0600, the node's own endpoint file format),
    //! so `ember-term` in an OSE terminal finds this node (#26, [provisional]); that folder is inside the
    //! server data dir, which the node itself refuses ([`denied_paths`]). The client
    //! ignores proxy variables ([`NodeClient::new_local`]), so the token never goes to a proxy named
    //! in the server's environment. Another OS user on the machine can
    //! connect to the port but cannot authenticate. The node serves file and terminal operations as
    //! the server user within its roots (`$HOME`), so the token equals the server token in power. It
    //! is reachable only through the relay routes, which stay behind `auth::protect`.
    //!
    //! Server restarts (FR-P6, #26): with [`LocalNodeOptions`] carrying a state dir and a keeper
    //! executable (what `main.rs` sets: `<data dir>/local-node` and the server binary itself, which
    //! answers `__keep-pty`), every terminal gets a PTY keeper and a record, as on a standalone node.
    //! A restarted server's local node reads the records, re-adopts the live keepers and lists the
    //! sessions again; a graceful stop ([`LocalNode::shutdown`]) saves each screen first. Without
    //! options (tests, `EMBER_NODE_KEEP_PTY=0`) the node has no state dir, starts no keepers and its
    //! terminals are children of the server and end with it (#474). Dropping [`LocalNode`] aborts the
    //! accept task, which closes the listener; connections already accepted (an attach WebSocket in
    //! flight) are separate tasks and keep running until they end. At most [`MAX_LOCAL_TERMS`]
    //! terminals run at once.

    use std::net::SocketAddr;

    use anyhow::Context;
    use ember_node::api::{self, Node};
    use ember_network::node_proto::client::NodeClient;
    use ember_network::work::client::WorkClient;
    use ember_node::config::{LocalEndpoint, NodeConfig};
    use ember_server::computers::LocalComputer;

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

    /// Where `ember-term` is: `EMBER_TERM_BIN` (a file), else next to the server binary (`exe`).
    pub fn find_ember_term_dir(env_bin: Option<std::ffi::OsString>, exe: Option<std::path::PathBuf>) -> Option<std::path::PathBuf> {
        if let Some(p) = env_bin.filter(|v| !v.is_empty()).map(std::path::PathBuf::from) {
            return p.is_file().then(|| p.parent().map(std::path::Path::to_path_buf)).flatten();
        }
        let dir = exe?.parent()?.to_path_buf();
        dir.join("ember-term").is_file().then_some(dir)
    }

    /// The most terminals the local node runs at once (#474); creating one more answers 409.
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

    /// Where the local node keeps terminal records and which executable runs its PTY keepers.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct LocalNodeOptions {
        pub state_dir: Option<std::path::PathBuf>,
        pub keeper: Option<std::path::PathBuf>,
    }

    impl LocalNodeOptions {
        /// Pure choice from the inputs: state dir `EMBER_LOCAL_NODE_STATE_DIR` (`state_override`), else
        /// `<data_dir>/local-node`. Its own folder, not `~/.ember/node`, because a standalone ember node
        /// on the same machine locks and owns that one. `keep_pty` is `EMBER_NODE_KEEP_PTY`: `0`,
        /// `false` or `no` turns keepers (and with them survival) off; `exe` is the server binary.
        pub fn choose(
            data_dir: &std::path::Path,
            state_override: Option<std::path::PathBuf>,
            keep_pty: Option<&str>,
            exe: Option<std::path::PathBuf>,
        ) -> LocalNodeOptions {
            if matches!(keep_pty, Some("0") | Some("false") | Some("no")) {
                return LocalNodeOptions::default();
            }
            let state_dir = state_override.filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| data_dir.join("local-node"));
            LocalNodeOptions { state_dir: Some(state_dir), keeper: exe }
        }

        /// [`LocalNodeOptions::choose`] from the environment and `std::env::current_exe`.
        pub fn from_env(data_dir: &std::path::Path) -> LocalNodeOptions {
            let keep = std::env::var("EMBER_NODE_KEEP_PTY").ok();
            Self::choose(
                data_dir,
                std::env::var_os("EMBER_LOCAL_NODE_STATE_DIR").map(std::path::PathBuf::from),
                keep.as_deref(),
                std::env::current_exe().ok(),
            )
        }

        /// True when the state dir holds terminal records of a previous run, so the server starts
        /// the local node at once and the keepers' programs are read again (a PTY nobody reads
        /// blocks its program once the kernel buffer is full).
        pub fn has_records(&self) -> bool {
            let Some(dir) = &self.state_dir else { return false };
            std::fs::read_dir(dir.join("terms"))
                .map(|rd| rd.flatten().any(|e| e.path().extension().is_some_and(|x| x == "json")))
                .unwrap_or(false)
        }
    }

    pub struct LocalNode {
        addr: SocketAddr,
        token: String,
        terms: std::sync::Arc<ember_node::term::Terms>,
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
        /// OSE data root ([`denied_paths`]). Needs a Tokio runtime.
        pub fn start() -> anyhow::Result<LocalNode> {
            Self::start_with(&LocalNodeOptions::default())
        }

        /// [`LocalNode::start`] with a state dir and keeper ([`LocalNodeOptions`], FR-P6).
        pub fn start_with(opts: &LocalNodeOptions) -> anyhow::Result<LocalNode> {
            let handle = tokio::runtime::Handle::try_current().context("the local node needs a Tokio runtime")?;
            let token = new_token()?;
            let roots = std::env::var_os("HOME").map(std::path::PathBuf::from).map(|p| absolute("HOME", p)).into_iter().collect();
            let mut config = NodeConfig::new(token.clone(), roots).with_denied(denied_from_env());
            config.state_dir = opts.state_dir.clone();
            config.pty_keeper = opts.keeper.clone();
            let node = Node::new(config)?;
            node.terms().set_max_running(MAX_LOCAL_TERMS);
            let terms = node.terms().clone();
            let work = WorkClient::in_process(ember_node::work::handler(node.clone()));
            let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            std_listener.set_nonblocking(true)?;
            let addr = std_listener.local_addr()?;
            let listener = {
                let _guard = handle.enter();
                tokio::net::TcpListener::from_std(std_listener)?
            };
            if let Some(dir) = &opts.state_dir {
                // ember-term (VS Code tasks in an OSE window) finds the node through this file, the
                // way it finds a standalone daemon (EMBER_NODE_STATE_DIR is set on the OSE child).
                if let Err(e) = LocalEndpoint::for_addr(addr, &token).write(dir) {
                    tracing::warn!("local node: cannot write {}: {e}", dir.join(ember_node::config::LOCAL_ENDPOINT_FILE).display());
                }
            }
            let task = handle.spawn(async move {
                if let Err(e) = api::serve(listener, node).await {
                    tracing::warn!("local node stopped: {e}");
                }
            });
            Ok(LocalNode { addr, token, terms, work, task })
        }

        pub fn addr(&self) -> SocketAddr {
            self.addr
        }

    }

    impl LocalComputer for LocalNode {
        fn node_client(&self) -> anyhow::Result<NodeClient> {
            Ok(NodeClient::new_local(format!("http://{}", self.addr), self.token.clone())?)
        }

        fn work(&self) -> WorkClient {
            self.work.clone()
        }

        fn shutdown(&self) {
            self.terms.shutdown();
        }
    }
}
