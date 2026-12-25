use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use ember_server::accounts::Accounts;
use ember_server::agents::antigravity::{self, AntigravityAdapter, HookBroker};
use ember_server::agents::claude_code::ClaudeCodeAdapter;
use ember_server::agents::codex::CodexAdapter;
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
/// - `EMBER_MOUNT`: `auto` (default), `nfs`, `fuse`, `projfs` or `off`. Mounts a session's
///   project directory from its computer, at the same path with `nfs` / `fuse` (build features
///   `mount-nfs` / `mount-fuse`), in a new directory under `EMBER_MOUNT_DIR` (default
///   `<temp>/ember-mounts`) with `projfs` on Windows (build feature `mount-projfs`);
///   `EMBER_MOUNT_SHADOW=1` allows mounting over a non-empty local directory,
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
/// `ember-server __sandbox-run …` supervises a sandboxed command of the local node (see
/// `ember_platform::sandbox`): dispatched before any runtime or logging starts, as in
/// `ember-node`.
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(ember_platform::sandbox::SUPERVISOR_SUBCOMMAND) {
        // The local node's supervisor of a sandboxed command with placeholders.
        std::process::exit(ember_platform::sandbox::supervisor_main(&args[2..]));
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
    ember_network::keystore::install_from_env()?;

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
    // An agent's runs (FR-L18.11): runs left running by the last server are marked interrupted.
    let runs = ember_server::runs::Runs::open(&data_dir.join("runs.db"))?;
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
        // The unix socket directory holds the shim and PTY keeper sockets (FR-D3a). It is made
        // here, before any agent starts, so the OS sandbox can hide it (bwrap hides only what
        // exists); agents reach only its `agent/` subdirectory (`sandbox::allowed_for`).
        #[cfg(unix)]
        {
            let sockets = ember_platform::socket::dir();
            ember_platform::socket::ensure_private_dir(&sockets)?;
            denied.push(sockets);
        }
        ember_server::sandbox::install(ember_server::sandbox::from_env(denied));
    }
    // Agents run under per-session shims and outlive this server (FR-S8, EMBER_SESSION_SHIM=off
    // keeps direct children). Stopping the server leaves the shims, and so the agents, running.
    let shim_runtime = match ember_server::agents::proc::find_shim_bin() {
        Some(bin) if ember_server::agents::proc::shim_enabled() => {
            let dir = data_dir.join("shims");
            ember_server::session_shim::private_dir(&dir)?;
            let rt = ember_server::agents::proc::ShimRuntime { bin, dir, sockets: None, store: store.clone() };
            ember_server::agents::proc::install_runtime(rt.clone());
            Some(rt)
        }
        _ => {
            tracing::warn!("session shims off; agents stop with the server");
            None
        }
    };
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
    // The scripted test agent, in test builds only (SPEC FR-D1, #1386).
    #[cfg(feature = "scripted-agent")]
    adapters.push(Arc::new(ember_server::agents::scripted::ScriptedAdapter));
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
    // What the start prints for devices, for the test hook `GET /api/test-hooks/transport`.
    let mut printed_transport: Option<ember_server::test_hooks::TransportInfo> = None;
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
        let device_line = server_transport::device_line(listen, relay_role, &t.local_addr());
        if let Some(line) = &device_line {
            println!("{line}");
        }
        printed_transport = Some(ember_server::test_hooks::TransportInfo {
            peer: t.peer_id().to_string(),
            addr: t.local_addr(),
            device_line,
        });
        Some(ServerTransport::new(t))
    } else {
        None
    };
    let dialer = net.as_ref().map(|n| n.dialer.clone());
    // Computers and switching (FR-X1–FR-X3, FR-S7 v0); tables live in the main store.
    let computer_registry = Registry::new(store.clone());
    let browser_egress_store: Arc<dyn ember_server::browser::EgressStore> = store.clone();
    let store_for_mcp = store.clone();
    let store_for_tools = store.clone();
    let store_for_server_clis = store.clone();
    let store_for_channels = store.clone();
    let store_for_guest = store.clone();
    let store_for_editor = store.clone();
    let store_for_vscode_extensions = store.clone();
    let store_for_markets = store.clone();
    let store_for_owner_profile = store.clone();
    let store_for_summaries = store.clone();
    let store_for_preferences = store.clone();
    // One `Enrol` for the whole process: the owner's routes (mint, confirm, deny) and the enrol door
    // (redeem, poll, from step C3a) share its failure windows and its pending-token map, which live per instance.
    let enrol = computers::enrol::Enrol::with_server_key(store.clone(), server_key, transport_on);
    let sessions = Sessions::new(store, adapters);
    // The reference files of agents made from a 지식 conversation (FR-S19 (3)).
    sessions.set_reference_dir(ember_server::runtime_dir::runtime_dir(&data_dir).join("knowledge-reference"));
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
    computers.set_runs(runs.clone());
    // The CLIs registered in the Tools section run here when a node's terminal or command calls
    // them: every process the server starts on a computer is offered them, and the calls
    // come back on the work connections, or in this process from the local node.
    {
        use ember_server::api::tools::server_cli::{Approvals, CallOrigins, MountedProjects, ServerClis};
        let approvals: Arc<dyn Approvals> = Arc::new(sessions.clone());
        let clis = ServerClis::new(
            store_for_server_clis,
            Arc::new(CallOrigins::default()),
            approvals,
            Arc::new(MountedProjects::new(&computers)),
        );
        computers.serve_server_clis(Arc::new(clis));
    }
    // The local computer is this binary's own node, handed to the server (SPEC FR-D1 process
    // structure, the one exception). Its terminals are core terminal keepers, which outlive this
    // process (FR-P9); the node finds them again when it starts.
    #[cfg(feature = "local-node")]
    computers.set_local_start(local_node::start(local_node::LocalNodeOptions::from_env(&data_dir)));
    // Claude Code's file tools on other computers (EMBER_MOUNT=off|nfs|fuse|projfs|auto).
    // Opened like every other node client, so computers registered by peer mount too.
    if let Some(mounts) = computers::mount::ProjectMounts::from_env(computers.node_fs()) {
        if let Err(e) = computers.enable_mounts(mounts, None) {
            tracing::warn!("project mount disabled: {e:#}");
        }
    } else {
        tracing::warn!(
            "project mount off ({}); Claude Code and ACP sessions on other computers are refused at start",
            computers::mount::unavailable_reason()
        );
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
                    Ok(Some(computers::work_client(&comp, d.as_ref())?.serving("", sid)))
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
                let work = computers.work(&computer_id).map_err(|e| e.to_string())?;
                match work.fs_stat(path.clone()).await {
                    Ok(st) if st.kind() == ember_network::work::FileKind::Dir => Ok(()),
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
    // The integrations' agent tool sets (FR-S14c): after the registry, with the connections the
    // server holds (read once here, shared with the Tools catalogue's cards).
    let provisioning = std::sync::Arc::new(ember_server::api::integration_cards::Provisioning::from_data_dir(&data_dir)?);
    let integrations = ember_server::integrations::AgentIntegrations::new(store_for_mcp.clone(), provisioning.clone());
    integrations.install(&sessions);
    // Registered skills the session's access allows (FR-S18).
    ember_server::skills::install(store_for_mcp.clone(), &sessions, ember_server::runtime_dir::runtime_dir(&data_dir));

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
    // FR-X4: node jobs started for sessions; their followers start again for every computer with
    // an unreported job, after A2A delivery runs so a report can enter its session.
    let session_jobs = ember_server::jobs::SessionJobs::new(
        a2a.clone(),
        sessions.clone(),
        Arc::new(ember_server::jobs::ComputersJobs { computers: computers.clone(), sessions: sessions.clone() }),
        ember_server::jobs::JobTimes::default(),
    );
    session_jobs.start();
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
    // The MCP gateway's call route (FR-S14): agents run here, so it is served locally only.
    let mcp_calls = ember_server::mcp::calls::router(a2a.clone(), sessions.clone(), mcp.clone());
    let integration_calls = ember_server::integrations::calls::router(a2a.clone(), sessions.clone(), integrations);
    let skill_calls = ember_server::skills::calls_router(a2a.clone(), sessions.clone(), mcp.clone());
    let github_status = ember_server::api::integrations::GithubStatus::default();
    // The Gmail weekly summary (FR-S14g) sends from the same connections in the background.
    let _weekly_summaries = ember_server::api::integration_cards::spawn_weekly_summaries(
        provisioning.clone(),
        store_for_summaries,
    );
    // Slack approvals through Socket Mode (FR-S14d).
    ember_server::api::integration_cards::slack::start(store_for_tools.clone(), provisioning.clone(), sessions.clone());
    // The Discord bridge (FR-L38a) uses the same connections.
    let discord_bridge = ember_server::api::integration_cards::discord_bridge::DiscordBridge::new(
        store_for_tools.clone(),
        sessions.clone(),
        provisioning.clone(),
    );
    discord_bridge.clone().start();
    // FR-L18.14: every new session's start commit, for its 변경 사항 card.
    let _ = ember_server::api::git::record_start_commits(sessions.clone(), computers.clone());
    let app = ember_server::api::router(sessions.clone())
        .merge(computers::api::router(computers.clone(), sessions.clone()))
        .merge(computers::terms::router(computers.clone()))
        .merge(ember_server::runs::router(runs.clone(), sessions.clone()))
        .merge(computers::metrics::router(computers.clone()))
        .merge(computers::fs::router(computers.clone()))
        .merge(computers::transfers::router(computers.clone()))
        .merge(computers::ports::router(computers.clone()))
        .merge(computers::manager_forward::router(computers.clone()))
        .merge(ember_server::api::harnesses::router(sessions.clone(), computers.clone()))
        .merge(ember_server::api::git::router(sessions.clone(), computers.clone()))
        .merge(ember_server::api::session_outputs::router(sessions.clone(), computers.clone(), provisioning.clone()))
        .merge(ember_server::api::integrations::router(sessions.clone(), computers.clone(), github_status.clone()))
        .merge(ember_server::api::ide::router_with_computers(sessions.clone(), ide, computers.clone()))
        .merge({
            let markets = std::sync::Arc::new(ember_server::api::ide_markets::Markets::new(
                store_for_markets,
                std::sync::Arc::new(ember_server::api::ide_markets::HttpProbe::new()),
            ));
            ember_server::api::ide_extensions::router(computers.clone(), markets.clone())
                .merge(ember_server::api::ide_markets::router(markets))
        })
        .merge(ember_server::vscode_extensions::router(
            Arc::new(ember_server::vscode_extensions::VscodeExtensions::new(
                store_for_vscode_extensions,
                Arc::new(ember_server::vscode_extensions::NodeLists(computers.clone())),
                Arc::new(ember_server::vscode_extensions::Web::new()?),
            )),
            editor_settings.clone(),
        ))
        .merge(ember_server::editor_settings::router(editor_settings))
        .merge(ember_server::owner::profile::router(store_for_owner_profile))
        // FR-S27: the owner's time zone and language.
        .merge(ember_server::owner::preferences::router(store_for_preferences))
        .merge(ember_server::schedules::api::agent_router(scheduler.clone(), a2a.clone()))
        .merge(ember_server::schedules::api::router(scheduler))
        .merge(ember_server::api::tools::router_with_integrations(
            store_for_tools.clone(),
            mcp.clone(),
            provisioning.clone(),
            github_status,
        ))
        // FR-S21: web screens; the agent route checks the runtime token itself.
        .merge(ember_server::api::web::router(sessions.clone(), computers.clone(), a2a.clone()))
        .merge(discord_bridge.router())
        .merge(ember_server::mcp::api::router(mcp))
        .merge(ember_server::channels::api::router_with_a2a_door(store_for_channels, sessions.clone(), &data_dir, a2a.clone(), guest_door.clone()))
        .merge(ember_server::jobs::api::router(session_jobs, a2a.clone()))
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
    // Test hooks for subprocess tests (SPEC FR-D1 test hooks): local TCP only, off unless
    // EMBER_TEST_HOOKS=1.
    let app = if ember_server::test_hooks::enabled(std::env::var(ember_server::test_hooks::ENV).ok().as_deref()) {
        tracing::warn!("{} is on: test hooks are served", ember_server::test_hooks::ENV);
        let app = app.merge(ember_server::test_hooks::router(sessions.clone()));
        match printed_transport {
            Some(info) => app.merge(ember_server::test_hooks::transport_router(info)),
            None => app,
        }
    } else {
        app
    };
    let local_app = app
        .merge(devices::api::router(devices.clone()))
        .merge(antigravity::router(agy_hooks))
        .merge(mcp_calls)
        .merge(integration_calls)
        .merge(skill_calls)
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
/// 2026-11-30, "이거만 예외로 허용"). Only `src/main.rs`, `src/main/` and the `composed` tests name
/// `ember_node`.
#[cfg(feature = "local-node")]
#[path = "main/local_node.rs"]
mod local_node;
