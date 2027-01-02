//! Ember's native client (SPEC §L): the launcher and conversation UI on dioxus-compose.
//!
//! No webview anywhere (E1, NFR-L2): the UI is drawn by dioxus-compose's Compose renderer, and
//! the only "browser" this app ever involves is the user's own, which it asks the OS to open
//! for VS Code Web. `tests/no_webview.rs` and `.github/scripts/checks/check-no-webview.sh` enforce it.
//!
//! - [`a2ui`]: A2UI surfaces sent in a conversation, parsed and kept without UI code (FR-L43).
//! - [`config`]: server URL and data paths.
//! - [`device_link`]: the app as a device of a server over the transport (FR-N9, #856).
//! - [`key_problem`]: why the app cannot get its device key at start (FR-S13).
//! - [`demo`]: the data served inside the app until a main server is chosen (FR-L44.1).
//! - [`services`]: tokio runtime, `crate::core::Client`, outbox.
//! - [`bridge`]: client changes → UI signals.
//! - [`model`]: pure view models (tested).
//! - [`owner_claim`]: the owner-presence claim at start (FR-S12, #842).
//! - [`open_editors`]: the editor windows of the shell process and their per-window state
//!   (FR-L31).
//! - [`open_windows`]: the record of the open IDE and editor windows, opened again at the next
//!   start, and the single-instance lock (FR-P8 (3)).
//! - [`window_port`]: the port a VS Code window keeps, so its unsaved text comes back (FR-P8 (3)).
//! - [`clock`]: the time the screens read, which a preview holds still (FR-L37).
//! - [`login_start`]: starting the app at login (FR-P8 (4b)).
//! - [`app_icon`]: the icon an installed web-screen app takes from its page (FR-L41.2).
//! - [`installed_apps`]: the web-screen apps installed from the 앱 list (FR-L41.2, #1243).
//! - [`self_update`]: the Velopack startup hook and the update check (NFR-R2, #880).
//! - [`ui`]: the screens.

pub mod a2ui;
pub mod a2ui_assets;
pub mod android;
pub mod atomic_file;
pub mod bridge;
pub mod capture;
pub mod clock;
pub mod config;
pub mod demo;
pub mod device_link;
pub mod account;
pub mod export;
pub mod fs_watch;
pub mod hub_pairing;
pub mod editor_backup;
pub mod app_icon;
pub mod installed_apps;
pub mod native_app;
pub mod lifecycle;
pub mod login_start;
pub mod editor_host;
pub mod editor_reach;
pub mod ide;
pub mod key_problem;
pub mod mobile_ide;
pub mod model;
pub mod open_editors;
pub mod open_windows;
pub mod owner_claim;
pub mod prefs;
pub mod question;
pub mod rivet;
pub mod self_update;
pub mod services;
pub mod terminal_cursor;
pub mod terminal_input;
pub mod terminal_reconnect;
pub mod terminal_list;
pub mod terminal_stream;
pub mod ui;
pub mod web_window;
pub mod window_port;

use std::sync::{Arc, Mutex};

use ember_network::Network;

use crate::core::Client;

use crate::app::config::AppConfig;
use crate::app::key_problem::KeyProblem;
use crate::app::model::Outbox;
use crate::app::services::{Services, install, services};

/// Build the services, start the client, open the window. Returns when the window closes.
pub fn launch() {
    if question::is_asked(std::env::args()) {
        show_question();
    }
    // The VS Code window's helper (INTENT D55, FR-W5b): the gateway and the `ember-ide-webview`
    // window it waits for, with no window of its own. It exits with that window.
    if let Some(args) = ide::parse_vscode_window_args(std::env::args()) {
        let args = args.unwrap_or_else(|e| {
            eprintln!("ember-app: {e}");
            std::process::exit(2);
        });
        if let Err(problem) = prepare(config::AppPlatform::Desktop) {
            show_key_problem(problem, true);
        }
        // Held to the end of this process: a window left open by an earlier run is not opened twice.
        let held = match open_windows::hold_window(&args.window_key()) {
            open_windows::WindowHold::Mine(lock) => lock,
            open_windows::WindowHold::Elsewhere => {
                open_windows::request_show(&args.window_key());
                // The window of a run that has just ended is about to close. One that stays is
                // in front now, and is not opened twice.
                match open_windows::hold_window_after_close(&args.window_key()) {
                    Some(lock) => Some(lock),
                    None => std::process::exit(ide::WINDOW_ALREADY_OPEN_EXIT_CODE),
                }
            }
        };
        // A request from before this window is met by opening it.
        open_windows::take_show_request(&args.window_key());
        let listener = match ide::window_listener(&args, held.as_ref()) {
            Ok(window_port::Listen::Open(listener)) => listener,
            Ok(window_port::Listen::Taken(port)) => {
                drop(held);
                show_port_taken(port);
            }
            Err(e) => {
                tracing::warn!("the VS Code window has no port: {e}");
                eprintln!("ember-app: {e}");
                std::process::exit(1);
            }
        };
        // A user close of the window forgets it here, in the helper, which can outlive the
        // shell, and is passed on as its own code (FR-P8 (3)).
        let code = match ide::run_vscode_window(&args, listener) {
            Ok(end) => {
                ide::forget_ended_window(&args, end);
                end.exit_code()
            }
            Err(e) => {
                tracing::warn!("the VS Code window ended: {e}");
                eprintln!("ember-app: {e}");
                1
            }
        };
        std::process::exit(code);
    }
    if let Err(problem) = prepare(config::AppPlatform::Desktop) {
        show_key_problem(problem, false);
    }
    open_window();
    shutdown();
}

/// Shows why there is no device key (FR-S13) and ends the process with that window. 다시 시도
/// starts the app again, so the keystore is asked again. The VS Code window's helper (`stand_in`)
/// asks in a process of its own ([`question`]).
pub(crate) fn show_key_problem(problem: KeyProblem, stand_in: bool) -> ! {
    tracing::error!("device key: {}", problem.detail);
    if stand_in {
        match question::ask(&question::Question::Key(problem)) {
            Ok(question::Answer::Retry) => run_helper_again(None),
            Ok(_) => {}
            Err(e) => tracing::error!("could not show the key problem: {e}"),
        }
        std::process::exit(2);
    }
    if !ui::cr::key_problem::launch(problem) {
        std::process::exit(2);
    }
    let again = std::env::current_exe().and_then(|exe| restart_command(exe, std::env::args_os().skip(1)).spawn());
    std::process::exit(match again {
        Ok(_) => 0,
        Err(e) => {
            tracing::error!("could not start the app again: {e}");
            1
        }
    })
}

/// Asks what to do while another program holds the VS Code window's port (FR-P8 (3), #1579), in a
/// process of its own ([`question`]). The window lock is given back before, for the helper that
/// starts again.
fn show_port_taken(port: u16) -> ! {
    tracing::warn!(port, "another program holds the VS Code window's port");
    match question::ask(&question::Question::PortTaken(port)) {
        Ok(question::Answer::Retry) => run_helper_again(None),
        Ok(question::Answer::AnyPort) => run_helper_again(Some(ide::ANY_PORT_FLAG)),
        // Not opened and not closed by the user: it stays recorded.
        Ok(question::Answer::Leave) => std::process::exit(0),
        Err(e) => {
            tracing::error!("could not ask about the VS Code window's port: {e}");
            std::process::exit(1)
        }
    }
}

/// Starts the VS Code window's helper again, with `flag` too, and ends as it did, because the
/// shell watches this process. This process has no window.
fn run_helper_again(flag: Option<&str>) -> ! {
    let args = std::env::args_os().skip(1).chain(flag.map(Into::into));
    let status = std::env::current_exe().and_then(|exe| restart_command(exe, args).status());
    std::process::exit(match status {
        Ok(status) => status.code().unwrap_or(1),
        Err(e) => {
            tracing::error!("could not start the VS Code window again: {e}");
            1
        }
    })
}

/// The process of [`question::ask`]: shows the question it reads and ends with the answer.
pub(crate) fn show_question() -> ! {
    use question::{Answer, Question};
    let answer = match question::read_question(std::io::stdin().lock()) {
        Ok(Question::PortTaken(port)) => ui::cr::port_taken::launch(port),
        Ok(Question::Key(problem)) => {
            if ui::cr::key_problem::launch(problem) { Answer::Retry } else { Answer::Leave }
        }
        Err(e) => {
            eprintln!("the question cannot be read: {e}");
            std::process::exit(2);
        }
    };
    std::process::exit(answer.exit_code())
}

/// Everything before a window: logging, configuration, the runtime, the client (cache, demo
/// data or the server connection), prefs and the installed services. Every entry point runs
/// it once: the desktop `main` through [`launch`], and the Android entry (`android`, FR-L36).
/// Without this device's key nothing is installed, and the entry point shows the reason (FR-S13).
pub(crate) fn prepare(platform: config::AppPlatform) -> Result<(), KeyProblem> {
    // The VS Code window's helper only dials the relay with the client's `Api` (INTENT D55).
    prepare_as(platform, ide::parse_vscode_window_args(std::env::args()).is_some())
}

/// [`prepare`] for a process beside the shell (`helper`): the same server and credential, with no
/// push connection, no sync and no cache writer of its own. The web screen window is one
/// (FR-L41.4 (1)).
pub fn prepare_as(platform: config::AppPlatform, helper: bool) -> Result<(), KeyProblem> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("EMBER_LOG").unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("warn,ember_client::app=info,ember_client::core=info")
            }),
        )
        .try_init();
    // The preview script refuses a build whose log lacks this line (FR-L37).
    if capture::ON {
        tracing::info!("review hooks on");
    }

    // This device's key is kept in the OS keystore where one answers (FR-S13).
    ember_network::keystore::install_from_env()
        .map_err(|e| KeyProblem::installing(format!("{e:#}"), ember_network::keystore::Mode::from_env().ok()))?;

    let config = AppConfig::from_env().with_platform(platform);
    // The app's own data folder is the last place the server token is looked for (FR-S11, #982):
    // on Windows a program started from the Start menu has no HOME, and a server in WSL writes
    // its token where the Windows app cannot see it.
    if let Some(dir) = config.data_dir.as_deref() {
        crate::core::token::set_app_data_dir(dir);
    }
    // Prefs first: the saved main server decides the reach, or demo with none (FR-L44.1, FR-N9).
    let initial_prefs = config
        .prefs_path()
        .map(|p| prefs::load(&p))
        .unwrap_or_default();
    let (config, demo_chosen) = match main_server_from_env(&initial_prefs) {
        Ok(config::MainServer::Transport(peer)) => (config.with_peer(Some(peer)), false),
        Ok(config::MainServer::Http) => (config, false),
        Ok(config::MainServer::Demo) => (config, true),
        Err(e) => {
            eprintln!("ember-app: {e}. Give the server's peer id, <peer id>@<ip>:<port>, or the address JSON it prints at start");
            std::process::exit(2);
        }
    };
    tracing::info!(server = %config.server_url, demo = demo_chosen, data = ?config.data_dir, "starting ember-app");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("ember-io")
        .enable_all()
        .build()
        .expect("tokio runtime");

    // Over the transport (FR-N9): start this device's network with its key (FR-D2); the client and the app's own
    // calls both go through the one `Api` (it keeps the network running).
    let bind = |setting: &device_link::PeerSetting| -> Result<device_link::DeviceLink, KeyProblem> {
        let Some(dir) = config.data_dir.as_deref() else {
            eprintln!("ember-app: no data directory for the device key; set EMBER_DATA_DIR");
            std::process::exit(2);
        };
        let key = device_link::load_key(dir)?;
        match rt.block_on(Network::start(device_link::network_config(key, setting))) {
            Ok(network) => {
                let l = device_link::DeviceLink::new(network, setting.addr.clone());
                tracing::info!(device = %l.peer_id(), server = %setting.addr.peer, "reaching the server over the transport");
                Ok(l)
            }
            Err(e) => {
                eprintln!("ember-app: cannot start the network: {e}");
                std::process::exit(2);
            }
        }
    };
    let link = config.server_peer.as_ref().map(bind).transpose()?;

    // Loads the cached snapshot (FR-L1): the first frame shows cached projects and sessions
    // before any network answer.
    let client = match &link {
        Some(l) => rt.block_on(Client::with_api(config.client_config(), l.api())),
        None => match rt.block_on(Client::new(client_config_for(&config, demo_chosen))) {
            Ok(c) => c,
            Err(e) => {
                // Only a malformed EMBER_SERVER_URL gets here.
                eprintln!(
                    "ember-app: {e}. Set EMBER_SERVER_URL to the main server, e.g. {}",
                    config::DEFAULT_SERVER_URL
                );
                std::process::exit(2);
            }
        },
    };
    // No main server chosen (FR-L44.1): the app serves its demo source; the push connection and
    // sync workers stay off so nothing waits for a server.
    let demo = demo_chosen.then(|| {
        let now = demo::now_ms();
        let data_dir = config
            .data_dir
            .clone()
            .unwrap_or_else(|| std::env::temp_dir().join("ember-demo"));
        let source =
            demo::DemoSource::with_data_dir(now, data_dir).expect("데모 폴더를 만들 수 없습니다");
        for input in source.inputs(now) {
            client.apply(input);
        }
        tracing::info!("demo mode: serving demo data, no server contacted");
        source
    });
    if demo.is_none() && !helper {
        // Push connection, resync worker and cache writer (they need the runtime's context).
        let _guard = rt.enter();
        client.start();
    }

    let shared_ui = ui::coexist::SharedUi::new(initial_prefs.clone());
    let check = link.as_ref().filter(|_| demo.is_none() && !helper).map(|l| l.api());
    install(Services {
        config,
        rt,
        client,
        demo,
        outbox: Arc::new(Mutex::new(Outbox::default())),
        initial_prefs,
        ui: shared_ui,
    });
    // The review hook opened the account sheet at start: it asks about this computer's server as
    // a press of the button does (FR-L44.3).
    if services().ui.account_open.get_untracked() {
        check_local_server();
    }
    // A device the server refuses, or a server out of reach, reads as one Korean sentence at
    // start (FR-N9).
    if let Some(api) = check {
        services().rt.spawn(async move {
            if let Err(text) = device_link::check(&api).await {
                tracing::warn!("server check over the transport failed: {text}");
                ui::cr::notice::post(text);
            }
        });
    }
    Ok(())
}

/// The client's configuration for this run. On demo data the client has no cache file
/// (FR-L44.1): it neither shows a server's cached snapshot under the demo rows nor writes demo
/// data where a server's snapshot goes.
fn client_config_for(config: &AppConfig, demo: bool) -> crate::core::ClientConfig {
    let mut c = config.client_config();
    if demo {
        c.cache_path = None;
    }
    c
}

/// [`config::main_server`] from the environment and the saved prefs (FR-L44.1).
fn main_server_from_env(prefs: &prefs::Prefs) -> Result<config::MainServer, String> {
    let set = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    config::main_server(
        set(device_link::SERVER_PEER_ENV).as_deref(),
        set("EMBER_SERVER_URL").is_some(),
        set(ember_network::transport::RELAY_URL_ENV).is_some(),
        prefs.server_peer.as_deref(),
        prefs.server_relay.as_deref(),
        prefs.server_local,
    )
}

/// Whether `EMBER_SERVER_PEER` or `EMBER_SERVER_URL` names the server for this run
/// ([`config::server_fixed_by_env`]).
pub fn server_fixed_by_env() -> bool {
    config::server_fixed_by_env(
        std::env::var(device_link::SERVER_PEER_ENV).ok().as_deref(),
        std::env::var("EMBER_SERVER_URL").ok().as_deref(),
    )
}

/// The desktop windows: the component gallery or the shell, whose process also holds every
/// editor window (FR-L31).
fn open_window() {
    // Phase 1 review window (#220): the compose-rust components, no app (FR-L37).
    #[cfg(any(test, feature = "review-capture"))]
    if let Some(pref) = ui::cr::gallery::requested() {
        if claims_owner(Launch::Gallery) {
            start_owner_claim();
        }
        ui::cr::gallery::launch(pref);
        return;
    }
    // Default launch (#220 phase 8): start the background bridge and open the compose-rust
    // shell. `EMBER_CR_SHELL` still overrides the initial theme preference when set.
    bridge::start_shared();
    if claims_owner(Launch::Shell) {
        start_owner_claim();
    }
    start_self_update();
    // After the update check started: it says whether the installer installed this build,
    // and only such a build is started at login (FR-P8 (4b)).
    login_start::apply(services().initial_prefs.start_at_login);
    // The windows of the last run open again once the server answers (FR-P8 (3)); only the
    // desktop shell with more than one window does it, and only the app holding the
    // single-instance lock.
    open_windows::start(reopens(Launch::Shell, ui::cr::shell::MULTI_WINDOW));
    let pref = ui::cr::shell::requested().unwrap_or_else(|| services().initial_prefs.theme);
    ui::cr::shell::launch(pref);
}

/// Which desktop window a process opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Launch {
    /// The compose-rust shell, with the editor windows it opens.
    Shell,
    /// The component gallery (review-capture builds only, no app).
    #[cfg(any(test, feature = "review-capture"))]
    Gallery,
}

/// Whether a process that opens `launch` claims the owner key (FR-S12, #842): the shell does,
/// because it and its editor windows send owner routes; the gallery reaches no server.
fn claims_owner(launch: Launch) -> bool {
    matches!(launch, Launch::Shell)
}

/// Claims the owner key for a real server on this computer (FR-S12, #842) and keeps the claim
/// for the life of the app. Nothing in demo mode, over the transport, or for a server
/// elsewhere. The editor windows are this process's, so they send the key the shell holds.
fn start_owner_claim() {
    let s = services();
    let api = s.client.api();
    let endpoint = crate::core::owner::OwnerEndpoint::from_env();
    if !owner_claim::applicable(s.demo.is_some(), api.base_url(), api.peer().is_some(), endpoint.as_ref()) {
        return;
    }
    #[cfg(any(unix, windows))]
    if let Some(endpoint) = endpoint {
        let hooks = Arc::new(AppClaimHooks { api: api.clone() });
        owner_claim::install(owner_claim::spawn(
            s.rt.handle(),
            endpoint,
            owner_claim::CLAIMANT_NAME.to_string(),
            hooks,
            owner_claim::Backoff::default(),
        ));
    }
}

/// The update check (NFR-R2, #880): once at start of the shell process, on the runtime's
/// blocking pool. A build Velopack did not install shows that in 설정 and checks nothing.
fn start_self_update() {
    let feed = self_update::feed_from_env();
    let backend = self_update::open_backend(&feed);
    tracing::info!(?feed, installed = backend.is_some(), "self-update");
    let attempt = services().config.update_attempt_path();
    self_update::start(services().rt.handle(), backend, attempt, |state| {
        ui::coexist::shared_ui().self_update.set(state.clone());
        if let Some(text) = self_update::notice_text(state) {
            ui::cr::notice::post(text);
        }
    });
}

/// The claim's key goes to the app's `Api`; its state goes to the screens.
struct AppClaimHooks {
    api: crate::core::api::Api,
}

impl owner_claim::ClaimHooks for AppClaimHooks {
    fn set_key(&self, key: Option<&crate::core::owner::OwnerKey>) -> bool {
        self.api.set_owner_key(key)
    }

    fn view(&self, view: owner_claim::ClaimView) {
        ui::coexist::shared_ui().owner_claim.set(view);
    }

    fn notice(&self, text: String) {
        ui::cr::notice::post(text);
    }
}

/// Whether a process that opens `launch` opens the windows of the last run again (FR-P8 (3)):
/// the shell, on an OS with more than one window. The gallery reaches no server, Android's one
/// window is the screen, and the `--vscode-window` helper never gets here.
fn reopens(launch: Launch, multi_window: bool) -> bool {
    matches!(launch, Launch::Shell) && multi_window
}

/// Opens the account button's sheet (FR-L44.2). On demo data the sheet offers this computer's
/// server, so it asks whether one runs ([`check_local_server`]).
pub fn open_account_sheet() {
    services().ui.account_open.set(true);
    check_local_server();
}

/// Asks whether a main server runs on this computer and writes the answer to
/// `SharedUi::local_server` (FR-L44.3). Nothing is asked where the sheet does not offer it: with
/// a server chosen, and on Android and iOS.
pub fn check_local_server() {
    let s = services();
    if s.demo.is_none() || !account::local_offered(s.config.platform) {
        return;
    }
    let state = s.ui.local_server;
    state.set(account::LocalServer::Checking);
    services::run_shared(account::probe(config::DEFAULT_SERVER_URL), move |answer| state.set(answer));
}

/// Set by [`choose_main_server`]: the exit path starts the app again when it is done.
static RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set with it after 연결 해제: the server's client cache is deleted instead of written
/// (FR-L44.5).
static DROP_CACHE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Saves `choice` as this device's main server and makes it take effect (FR-L44.4, L44.5).
/// The desktop app closes its windows, which runs the exit path ([`shutdown`]) and then starts
/// the app again; elsewhere the choice is saved and the notice says to open the app again.
pub fn choose_main_server(choice: account::Choice) {
    let s = services();
    s.ui.update_prefs(|p| choice.apply(p));
    if !account::restarts(s.config.platform) {
        ui::cr::notice::post(account::reopen_line(&choice));
        return;
    }
    use std::sync::atomic::Ordering;
    DROP_CACHE.store(choice == account::Choice::None, Ordering::SeqCst);
    RESTART.store(true, Ordering::SeqCst);
    // The shell stops composing its windows; the last one closing ends the window loop.
    s.ui.restarting.set(true);
}

/// The command that starts this app again: its own executable with the arguments this process
/// was started with (FR-L44.4).
pub fn restart_command(
    exe: std::path::PathBuf,
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> std::process::Command {
    let mut c = std::process::Command::new(exe);
    c.args(args);
    c
}

/// Flush the current state before the process exits or the window loop returns. The window
/// record is not written here: a quit keeps the windows that were open (FR-P8 (3)).
pub fn shutdown() -> i32 {
    let code = flush_and_stop();
    use std::sync::atomic::Ordering;
    if RESTART.swap(false, Ordering::SeqCst) {
        // After the flush and the single-instance lock's release, so the new process reads the
        // saved choice and takes the lock (FR-L44.4).
        match std::env::current_exe() {
            Ok(exe) => {
                if let Err(e) = restart_command(exe, std::env::args_os().skip(1)).spawn() {
                    tracing::warn!("could not start the app again: {e}");
                }
            }
            Err(e) => tracing::warn!("could not start the app again: no executable path: {e}"),
        }
    }
    code
}

fn flush_and_stop() -> i32 {
    // The unsaved buffers of every editor window still open first (hot exit, FR-L31.6a): nothing
    // else here needs them.
    editor_backup::flush_on_exit();
    open_windows::release();
    web_window::windows().let_go();
    let s = services();
    // A save still on the wire finishes (bounded) before the process ends and cuts it off.
    if !s.rt.block_on(crate::editor::writes::wait_settled(crate::editor::session::SHUTDOWN_WRITE_WAIT)) {
        tracing::warn!("a file save was still unfinished at exit");
    }
    let _guard = services::prefs_write_lock();
    let prefs = s.ui.prefs.get_untracked();
    let path = s.config.prefs_path();
    
    let drop_cache = DROP_CACHE.swap(false, std::sync::atomic::Ordering::SeqCst);
    flush_before_exit(path.as_deref(), &prefs, || {
        // Demo data is never written to the cache.
        if s.demo.is_none() && !drop_cache
            && let Err(e) = s.rt.block_on(s.client.flush_cache()) {
                tracing::warn!("final cache write failed: {e}");
            }
        s.client.stop();
        // After 연결 해제 the next start is demo: no server data stays behind (FR-L44.5).
        if drop_cache && let Some(cache) = s.config.cache_path() {
            drop_cache_file(&cache);
        }
    })
}

/// Deletes the client cache at `path`; a missing file is fine.
fn drop_cache_file(path: &std::path::Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!("could not delete the client cache {}: {e}", path.display()),
    }
}

fn flush_before_exit(
    path: Option<&std::path::Path>,
    prefs: &prefs::Prefs,
    flush_cache: impl FnOnce(),
) -> i32 {
    if let Some(path) = path
        && let Err(e) = prefs::save(path, prefs) {
            tracing::warn!("could not save prefs to {}: {e}", path.display());
        }
    flush_cache();
    0
}

#[cfg(test)]
mod restart_tests {
    /// FR-L44.1: on demo data the client reads and writes no cache file; with a server it does.
    #[test]
    fn fr_l44_1_the_demo_client_has_no_cache_file() {
        let config = crate::app::config::AppConfig::from_values(None, Some("/x".into()), None);
        assert_eq!(super::client_config_for(&config, true).cache_path, None);
        assert_eq!(super::client_config_for(&config, false).cache_path, config.cache_path());
    }

    /// FR-L44.4: the app starts again as it was started.
    #[test]
    fn fr_l44_4_the_restart_command_carries_the_same_arguments() {
        let c = super::restart_command("/opt/ember/ember-app".into(), ["--flag".into(), "값".into()]);
        assert_eq!(c.get_program(), "/opt/ember/ember-app");
        assert_eq!(c.get_args().collect::<Vec<_>>(), ["--flag", "값"]);
    }

    /// FR-L44.5: 연결 해제 leaves no server cache, and a missing one is not an error.
    #[test]
    fn fr_l44_5_dropping_the_cache_deletes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client-cache.json");
        std::fs::write(&path, b"{}").unwrap();
        super::drop_cache_file(&path);
        assert!(!path.exists());
        super::drop_cache_file(&path);
    }
}

#[cfg(test)]
mod shutdown_tests {
    #[test]
    fn fr_l31_1_editor_close_flushes_prefs_and_cache_before_exit() {
        let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::tempdir_in(scratch).unwrap();
        let path = dir.path().join("prefs.json");
        let mut prefs = crate::app::prefs::Prefs {
            keymap: crate::app::ui::keymap::Keymap::JetBrains,
            ..Default::default()
        };
        prefs.set_ide_target("ember", crate::app::ide::IdeKind::VsCode);
        let mut cache_flushed = false;
        let code = super::flush_before_exit(Some(&path), &prefs, || {
            assert_eq!(crate::app::prefs::load(&path), prefs);
            cache_flushed = true;
        });
        assert_eq!(code, 0);
        assert!(cache_flushed);
        assert_eq!(crate::app::prefs::load(&path), prefs);
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    /// The shell claims the owner key; its editor windows are the same process and send the key
    /// it holds (FR-S12, FR-L31). The gallery reaches no server.
    #[test]
    fn fr_s12_the_shell_claims_and_the_gallery_does_not() {
        assert!(claims_owner(Launch::Shell));
        assert!(!claims_owner(Launch::Gallery));
    }

    /// SPEC FR-P8 (3): only the desktop shell with more than one window opens the last run's
    /// windows again; the gallery and Android do not.
    #[test]
    fn fr_p8_windows_only_the_multi_window_shell_reopens() {
        assert!(reopens(Launch::Shell, true));
        assert!(!reopens(Launch::Shell, false), "Android's one window");
        assert!(!reopens(Launch::Gallery, true));
        let source = include_str!("mod.rs").split("#[cfg(test)]").next().unwrap();
        let shell = source.split("bridge::start_shared();").nth(1).unwrap();
        assert!(shell.contains("open_windows::start(reopens(Launch::Shell, ui::cr::shell::MULTI_WINDOW));"));
        let gallery = source.split("fn open_window()").nth(1).unwrap().split("return;").next().unwrap();
        assert!(gallery.contains("feature = \"review-capture\""), "review-capture builds only (FR-L37)");
        assert!(!gallery.contains("open_windows::start"), "the gallery reopens nothing");
    }

    /// No code path starts this app again to open an editor: the editor is a window of the shell
    /// process (FR-L31). Every source file of the crate is read, tests included, for the old
    /// process flag and the owner handoff that went with it.
    #[test]
    fn fr_l31_no_code_path_spawns_an_editor_process() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        assert!(files.len() > 50, "the crate's sources were not found: {}", files.len());
        let flag = concat!("\"--", "editor\"");
        let banned = [flag, concat!("spawn_", "editor"), concat!("owner_", "handoff"), concat!("EDITOR", "_ARG"), concat!("standalone", "_editor"), concat!("HANDOFF", "_ENV")];
        for file in files {
            let source = std::fs::read_to_string(&file).unwrap();
            for word in banned {
                assert!(!source.contains(word), "{} still has {word}", file.display());
            }
            if source.contains("current_exe") {
                assert!(!source.contains(concat!("--", "editor ")), "{} starts the app as an editor", file.display());
            }
        }
    }
}
