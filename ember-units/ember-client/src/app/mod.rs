//! Ember's native client (SPEC §L): the launcher and conversation UI on dioxus-compose.
//!
//! No webview anywhere (E1, NFR-L2): the UI is drawn by dioxus-compose's Compose renderer, and
//! the only "browser" this app ever involves is the user's own, which it asks the OS to open
//! for VS Code Web. `tests/no_webview.rs` and `.github/scripts/checks/check-no-webview.sh` enforce it.
//!
//! - [`config`]: server URL and data paths.
//! - [`device_link`]: the app as a device of a server over the transport (FR-N9, #856).
//! - [`demo`]: the data served inside the app when no server is given (demo only, #199).
//! - [`services`]: tokio runtime, `crate::core::Client`, extra server API, outbox.
//! - [`bridge`]: client changes → UI signals.
//! - [`model`]: pure view models (tested).
//! - [`owner_claim`]: the owner-presence claim at start (FR-S12, #842).
//! - [`self_update`]: the Velopack startup hook and the update check (NFR-R2, #880).
//! - [`ui`]: the screens.

pub mod android;
pub mod bridge;
pub mod config;
pub mod demo;
pub mod device_link;
pub mod export;
pub mod fs_watch;
pub mod hub_pairing;
pub mod editor_backup;
pub mod editor_host;
pub mod editor_reach;
pub mod ide;
pub mod model;
pub mod owner_claim;
pub mod owner_handoff;
pub mod prefs;
pub mod self_update;
pub mod server;
pub mod services;
pub mod terminal_input;
pub mod terminal_reconnect;
pub mod terminal_list;
pub mod terminal_stream;
pub mod ui;

use std::sync::{Arc, Mutex, OnceLock};

use dioxus_compose::prelude::*;

use crate::core::Client;

use crate::app::config::AppConfig;
use crate::app::model::Outbox;
use crate::app::server::ServerApi;
use crate::app::services::{Services, install, services};

/// Build the services, start the client, open the window. Returns when the window closes.
pub fn launch() {
    // The VS Code window's helper (INTENT D55, FR-W5b): the gateway and the `ember-ide-webview`
    // window it waits for, with no window of its own. It exits with that window.
    if let Some(args) = ide::parse_vscode_window_args(std::env::args()) {
        let args = args.unwrap_or_else(|e| {
            eprintln!("ember-app: {e}");
            std::process::exit(2);
        });
        prepare(config::AppPlatform::Desktop);
        let code = match ide::run_vscode_window(&args) {
            Ok(()) => 0,
            Err(e) => {
                tracing::warn!("the VS Code window ended: {e}");
                eprintln!("ember-app: {e}");
                1
            }
        };
        std::process::exit(code);
    }
    prepare(config::AppPlatform::Desktop);
    open_window();
    shutdown();
}

/// Everything before a window: logging, configuration, the runtime, the client (cache, demo
/// data or the server connection), prefs and the installed services. Every entry point runs
/// it once: the desktop `main` through [`launch`], and the Android entry (`android`, FR-L36).
pub(crate) fn prepare(platform: config::AppPlatform) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("EMBER_LOG").unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("warn,ember_client::app=info,ember_client::core=info")
            }),
        )
        .try_init();

    let config = AppConfig::from_env().with_platform(platform);
    // The app's own data folder is the last place the server token is looked for (FR-S11, #982):
    // on Windows a program started from the Start menu has no HOME, and a server in WSL writes
    // its token where the Windows app cannot see it.
    if let Some(dir) = config.data_dir.as_deref() {
        crate::core::token::set_app_data_dir(dir);
    }
    // Prefs first: the server address saved in 설정 decides the reach (FR-N9).
    let initial_prefs = config
        .prefs_path()
        .map(|p| prefs::load(&p))
        .unwrap_or_default();
    let config = match server_choice_from_env(&initial_prefs) {
        Ok(peer) => config.with_peer(peer),
        Err(e) => {
            eprintln!("ember-app: {e}. Give the server's peer id, <peer id>@<ip>:<port>, or the address JSON it prints at start");
            std::process::exit(2);
        }
    };
    tracing::info!(server = %config.server_url, data = ?config.data_dir, "starting ember-app");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("ember-io")
        .enable_all()
        .build()
        .expect("tokio runtime");

    // Over the transport (FR-N9): bind with this device's key; the client and the app's own
    // `ServerApi` both call through the one `Api` (it keeps the transport alive).
    let link = config.server_peer.as_ref().map(|setting| {
        let Some(dir) = config.data_dir.as_deref() else {
            eprintln!("ember-app: no data directory for the device key; set EMBER_DATA_DIR");
            std::process::exit(2);
        };
        let key = match device_link::load_key(dir) {
            Ok(k) => k,
            Err(e) => {
                eprintln!("ember-app: device key: {e}");
                std::process::exit(2);
            }
        };
        match rt.block_on(device_link::DeviceLink::bind(key, setting)) {
            Ok(l) => {
                tracing::info!(device = %l.peer_id(), server = %setting.addr.peer, "reaching the server over the transport");
                l
            }
            Err(e) => {
                eprintln!("ember-app: cannot bind the transport: {e}");
                std::process::exit(2);
            }
        }
    });

    // Loads the cached snapshot (FR-L1): the first frame shows cached projects and sessions
    // before any network answer.
    let client = match &link {
        Some(l) => rt.block_on(Client::with_api(config.client_config(), l.api())),
        None => match rt.block_on(Client::new(config.client_config())) {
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
    // Demo only (#199): with EMBER_DEMO_DATA=1 and no EMBER_SERVER_URL the app serves itself;
    // the push connection and sync workers stay off so nothing waits for a server.
    let demo = demo::active_from_env().then(|| {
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
    // The VS Code window's helper only dials the relay with the client's `Api`: no push
    // connection, no sync and no cache writer beside the shell's (INTENT D55).
    let vscode_helper = ide::parse_vscode_window_args(std::env::args()).is_some();
    if demo.is_none() && !vscode_helper {
        // Push connection, resync worker and cache writer (they need the runtime's context).
        let _guard = rt.enter();
        client.start();
    }

    let shared_ui = ui::coexist::SharedUi::new(initial_prefs.clone());
    let server = match &link {
        Some(l) => ServerApi::over_transport(l.api()),
        None => ServerApi::new(&config.server_url),
    };
    let server = match server {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ember-app: {e}");
            std::process::exit(2);
        }
    };
    let check = link.as_ref().filter(|_| demo.is_none() && !vscode_helper).map(|l| l.api());
    install(Services {
        config,
        rt,
        client,
        server,
        demo,
        outbox: Arc::new(Mutex::new(Outbox::default())),
        initial_prefs,
        ui: shared_ui,
    });
    // A device the server refuses, or a server out of reach, reads as one Korean sentence at
    // start (FR-N9); 설정 shows it again.
    if let Some(api) = check {
        services().rt.spawn(async move {
            if let Err(text) = device_link::check(&api).await {
                tracing::warn!("server check over the transport failed: {text}");
                ui::cr::notice::post(text);
            }
        });
    }
}

/// [`config::server_choice`] from the environment and the saved prefs (FR-N9).
fn server_choice_from_env(prefs: &prefs::Prefs) -> Result<Option<device_link::PeerSetting>, String> {
    let set = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    config::server_choice(
        set(device_link::SERVER_PEER_ENV).as_deref(),
        set("EMBER_SERVER_URL").is_some(),
        set(ember_network::transport::RELAY_URL_ENV).is_some(),
        prefs.server_peer.as_deref(),
        prefs.server_relay.as_deref(),
    )
}

/// The desktop windows: the standalone editor, the component gallery or the shell.
fn open_window() {
    if let Some(target) = ide::parse_editor_args(std::env::args()) {
        // Separate IDE window (FR-L31): `--editor <project> <folder>` opens the editor as its own
        // window in its own process: a Compose root with the HTML page in an `HtmlView`.
        // `EMBER_CR_SIZE=1100x400` opens a check window of that size beside the owner's.
        let (w, h): (u16, u16) = std::env::var("EMBER_CR_SIZE")
            .ok()
            .and_then(|v| {
                let (w, h) = v.split_once('x')?;
                Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
            })
            .unwrap_or((1280, 820));
        // The opened size stands in for a size the renderer has not reported yet (FR-L10.3, FR-L31.41).
        ui::window_size::record_opened(f32::from(w), f32::from(h));
        let title: &'static str = Box::leak(format!("{} - Ember", target.project).into_boxed_str());
        services().ui.standalone_editor.set(true);
        services().ui.editor.set(Some(target));
        // The editor window sends owner routes too (FR-S12, #1042): it claims like the shell,
        // naming the token its shell handed it, so the shell approves it without a sheet.
        if claims_owner(Launch::Editor) {
            start_owner_claim(owner_handoff::claim_name(owner_handoff::own_token()));
        }
        // A Compose root holding the editor page in an `HtmlView` (#301): the window's chrome and
        // size come from the Compose side, and the code editor and diff editor (WidgetViews inside
        // the page) get their events through the root since dioxus-compose a64f3b92 (#161).
        launch_builder()
            .with_window(ui::cr::shell::window_chrome(Window::new().with_title(title).with_size(w, h)))
            .launch(ui::editor_workbench::view::EditorRoot);
    } else if let Some(pref) = ui::cr::gallery::requested() {
        // Phase 1 review window (#220): the compose-rust components, no app.
        if claims_owner(Launch::Gallery) {
            start_owner_claim(owner_claim::CLAIMANT_NAME.to_string());
        }
        ui::cr::gallery::launch(pref);
    } else {
        // Default launch (#220 phase 8): start the background bridge and open the compose-rust
        // shell. `EMBER_CR_SHELL` still overrides the initial theme preference when set.
        bridge::start_shared();
        if claims_owner(Launch::Shell) {
            start_owner_claim(owner_claim::CLAIMANT_NAME.to_string());
        }
        start_self_update();
        let pref = ui::cr::shell::requested().unwrap_or_else(|| services().initial_prefs.theme);
        ui::cr::shell::launch(pref);
    }
}

/// Which desktop window a process opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Launch {
    /// The compose-rust shell.
    Shell,
    /// The separate editor window (`--editor`).
    Editor,
    /// The component gallery (review captures, no app).
    Gallery,
}

/// Whether a process that opens `launch` claims the owner key (FR-S12, #1042): the shell and the
/// separate editor window do, because both send owner routes; the gallery reaches no server.
fn claims_owner(launch: Launch) -> bool {
    matches!(launch, Launch::Shell | Launch::Editor)
}

/// Claims the owner key for a real server on this computer (FR-S12, #842) and keeps the claim
/// for the life of the app. Nothing in demo mode, over the transport, or for a server
/// elsewhere. The separate editor window (`--editor`) claims too (#1042) under `name`, which
/// carries the token its shell handed it ([`owner_handoff`]); the shell approves that claim
/// without a sheet. Without a token, or a shell that holds no key, it waits.
fn start_owner_claim(name: String) {
    let s = services();
    let api = s.client.api();
    let endpoint = crate::core::owner::OwnerEndpoint::from_env();
    if !owner_claim::applicable(s.demo.is_some(), api.base_url(), api.peer().is_some(), endpoint.as_ref()) {
        return;
    }
    #[cfg(any(unix, windows))]
    if let Some(endpoint) = endpoint {
        let hooks = Arc::new(AppClaimHooks { api: api.clone(), server: s.server.clone() });
        owner_claim::install(owner_claim::spawn(s.rt.handle(), endpoint, name, hooks, owner_claim::Backoff::default()));
    }
}

/// The update check (NFR-R2, #880): once at start of the main shell process, on the
/// runtime's blocking pool. The separate editor window (`--editor`) never checks. A build
/// Velopack did not install shows that in 설정 and checks nothing.
fn start_self_update() {
    let feed = self_update::feed_from_env();
    let backend = self_update::open_backend(&feed);
    tracing::info!(?feed, installed = backend.is_some(), "self-update");
    self_update::start(services().rt.handle(), backend, |state| {
        ui::coexist::shared_ui().self_update.set(state.clone());
    });
}

/// The claim's key goes to both HTTP clients of the app; its state goes to the screens.
struct AppClaimHooks {
    api: crate::core::api::Api,
    server: ServerApi,
}

impl owner_claim::ClaimHooks for AppClaimHooks {
    fn set_key(&self, key: Option<&crate::core::owner::OwnerKey>) -> bool {
        let client = self.api.set_owner_key(key);
        let server = self.server.set_owner_key(key);
        client && server
    }

    fn view(&self, view: owner_claim::ClaimView) {
        ui::coexist::shared_ui().owner_claim.set(view);
    }

    fn notice(&self, text: String) {
        ui::cr::notice::post(text);
    }

    fn handoff(&self, pid: u64, name: &str) -> bool {
        let mut reg = owner_handoff::registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.take(pid, name, std::time::Instant::now())
    }
}

/// Flush the current state before the process exits or the window loop returns.
pub(crate) fn shutdown() -> i32 {
    // The unsaved buffers of an editor window first (hot exit, FR-L31.6a): nothing else here needs them.
    editor_backup::flush_on_exit();
    let s = services();
    // A save still on the wire finishes (bounded) before the process ends and cuts it off.
    if !s.rt.block_on(crate::editor::writes::wait_settled(crate::editor::session::SHUTDOWN_WRITE_WAIT)) {
        tracing::warn!("a file save was still unfinished at exit");
    }
    let _guard = services::prefs_write_lock();
    let prefs = s.ui.prefs.get_untracked();
    let path = s.config.prefs_path();
    let code = flush_before_exit(path.as_deref(), &prefs, || {
        // Demo data is never written to the cache.
        if s.demo.is_none() {
            if let Err(e) = s.rt.block_on(s.client.flush_cache()) {
                tracing::warn!("final cache write failed: {e}");
            }
        }
        s.client.stop();
    });
    code
}

fn flush_before_exit(
    path: Option<&std::path::Path>,
    prefs: &prefs::Prefs,
    flush_cache: impl FnOnce(),
) -> i32 {
    if let Some(path) = path {
        if let Err(e) = prefs::save(path, prefs) {
            tracing::warn!("could not save prefs to {}: {e}", path.display());
        }
    }
    flush_cache();
    0
}

fn launch_builder() -> LaunchBuilder {
    // Used by the separate editor window only (FR-L31).
    LaunchBuilder::new()
        // The toolkit's own widgets follow the saved System / Light / Dark choice (FR-L28).
        .with_theme(
            // Inter, then Pretendard, for prose, JetBrains Mono for Mono, and the code panel
            // in `surface` (design review 2026-11-13 A1).
            ui::fonts::editor_theme(services().initial_prefs.theme.color_scheme()),
        )
        .with_window(Window::new().with_title("Ember"))
}

#[cfg(test)]
mod shutdown_tests {
    /// Set in the child process of [`fr_l31_1_closing_the_editor_runs_shutdown_and_exits`]: the
    /// data folder its services use.
    const CHILD_DIR: &str = "EMBER_TEST_CLOSE_EDITOR_DIR";

    /// The child half: services on their own data folder, a standalone editor window, a pref
    /// changed in memory only, then 에디터 닫기. `close_editor` exits the process.
    #[test]
    #[ignore = "run by fr_l31_1_closing_the_editor_runs_shutdown_and_exits in a child process"]
    fn fr_l31_1_child_closes_the_editor() {
        let Ok(dir) = std::env::var(CHILD_DIR) else { return };
        let data = std::path::PathBuf::from(dir);
        let config = crate::app::config::AppConfig::from_values(Some("http://127.0.0.1:9".to_string()), Some(data), None);
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let client = rt.block_on(crate::core::Client::new(config.client_config())).unwrap();
        let server = crate::app::server::ServerApi::new(&config.server_url).unwrap();
        let initial_prefs = crate::app::prefs::Prefs::default();
        let s = crate::app::services::install(crate::app::services::Services {
            config,
            rt,
            client,
            server,
            demo: None,
            outbox: std::sync::Arc::new(std::sync::Mutex::new(crate::app::model::Outbox::default())),
            ui: crate::app::ui::coexist::SharedUi::new(initial_prefs.clone()),
            initial_prefs,
        });
        s.ui.standalone_editor.set(true);
        // In memory only (`update_prefs` would save at once): only the exit path writes it.
        let mut prefs = s.ui.prefs.get_untracked();
        prefs.keymap = crate::app::ui::keymap::Keymap::JetBrains;
        s.ui.prefs.set(prefs);
        s.ui.close_editor();
        unreachable!("closing a standalone editor exits the process");
    }

    #[test]
    fn fr_l31_1_closing_the_editor_runs_shutdown_and_exits() {
        let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::tempdir_in(scratch).unwrap();
        // The libtest name is the module path without the crate name (`app::shutdown_tests::...`
        // since the client crates merged), so derive it rather than hard-code it.
        let module = module_path!().split_once("::").map_or(module_path!(), |(_, rest)| rest);
        let child = format!("{module}::fr_l31_1_child_closes_the_editor");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", child.as_str(), "--include-ignored", "--nocapture"])
            .env(CHILD_DIR, dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "the child did not exit cleanly: {:?}\n{stderr}", out.status);
        assert!(!stderr.contains("unreachable"), "{stderr}");
        let saved = crate::app::prefs::load(&dir.path().join("prefs.json"));
        assert_eq!(saved.keymap, crate::app::ui::keymap::Keymap::JetBrains, "prefs were not flushed on close");
    }

    #[test]
    fn fr_l31_1_editor_close_flushes_prefs_and_cache_before_exit() {
        let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::tempdir_in(scratch).unwrap();
        let path = dir.path().join("prefs.json");
        let mut prefs = crate::app::prefs::Prefs::default();
        prefs.keymap = crate::app::ui::keymap::Keymap::JetBrains;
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

    /// The separate editor window claims the owner key like the shell (FR-S12, #1042).
    #[test]
    fn fr_s12_the_editor_window_claims_too() {
        assert!(claims_owner(Launch::Shell));
        assert!(claims_owner(Launch::Editor));
        assert!(!claims_owner(Launch::Gallery));
    }
}
