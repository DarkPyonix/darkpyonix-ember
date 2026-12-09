//! Ember's native client (SPEC §L): the launcher and conversation UI on dioxus-compose.
//!
//! No webview anywhere (E1, NFR-L2): the UI is drawn by dioxus-compose's Compose renderer, and
//! the only "browser" this app ever involves is the user's own, which it asks the OS to open
//! for VS Code Web. `tests/no_webview.rs` and `.github/scripts/checks/check-no-webview.sh` enforce it.
//!
//! - [`a2ui`]: A2UI surfaces sent in a conversation, parsed and kept without UI code (FR-L43).
//! - [`config`]: server URL and data paths.
//! - [`device_link`]: the app as a device of a server over the transport (FR-N9, #856).
//! - [`demo`]: the data served inside the app when no server is given (demo only, #199).
//! - [`services`]: tokio runtime, `crate::core::Client`, outbox.
//! - [`bridge`]: client changes → UI signals.
//! - [`model`]: pure view models (tested).
//! - [`owner_claim`]: the owner-presence claim at start (FR-S12, #842).
//! - [`open_editors`]: the editor windows of the shell process and their per-window state
//!   (FR-L31).
//! - [`open_windows`]: the record of the open IDE and editor windows, opened again at the next
//!   start, and the single-instance lock (FR-P8 (3)).
//! - [`login_start`]: starting the app at login (FR-P8 (4b)).
//! - [`self_update`]: the Velopack startup hook and the update check (NFR-R2, #880).
//! - [`ui`]: the screens.

pub mod a2ui;
pub mod a2ui_assets;
pub mod android;
pub mod atomic_file;
pub mod bridge;
pub mod config;
pub mod demo;
pub mod device_link;
pub mod export;
pub mod fs_watch;
pub mod hub_pairing;
pub mod editor_backup;
pub mod login_start;
pub mod editor_host;
pub mod editor_reach;
pub mod ide;
pub mod mobile_ide;
pub mod model;
pub mod open_editors;
pub mod open_windows;
pub mod owner_claim;
pub mod prefs;
pub mod self_update;
pub mod services;
pub mod terminal_input;
pub mod terminal_reconnect;
pub mod terminal_list;
pub mod terminal_stream;
pub mod ui;

use std::sync::{Arc, Mutex};

use crate::core::Client;

use crate::app::config::AppConfig;
use crate::app::model::Outbox;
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
        // A user close of the window is passed on as its own code, so the shell forgets the
        // window (FR-P8 (3)).
        let code = match ide::run_vscode_window(&args) {
            Ok(end) => end.exit_code(),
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
    // calls both go through the one `Api` (it keeps the transport alive).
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
    let check = link.as_ref().filter(|_| demo.is_none() && !vscode_helper).map(|l| l.api());
    install(Services {
        config,
        rt,
        client,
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

/// The desktop windows: the component gallery or the shell, whose process also holds every
/// editor window (FR-L31).
fn open_window() {
    if let Some(pref) = ui::cr::gallery::requested() {
        // Phase 1 review window (#220): the compose-rust components, no app.
        if claims_owner(Launch::Gallery) {
            start_owner_claim();
        }
        ui::cr::gallery::launch(pref);
    } else {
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
}

/// Which desktop window a process opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Launch {
    /// The compose-rust shell, with the editor windows it opens.
    Shell,
    /// The component gallery (review captures, no app).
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
    self_update::start(services().rt.handle(), backend, |state| {
        ui::coexist::shared_ui().self_update.set(state.clone());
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

/// Flush the current state before the process exits or the window loop returns. The window
/// record is not written here: a quit keeps the windows that were open (FR-P8 (3)).
pub(crate) fn shutdown() -> i32 {
    // The unsaved buffers of every editor window still open first (hot exit, FR-L31.6a): nothing
    // else here needs them.
    editor_backup::flush_on_exit();
    open_windows::release();
    let s = services();
    // A save still on the wire finishes (bounded) before the process ends and cuts it off.
    if !s.rt.block_on(crate::editor::writes::wait_settled(crate::editor::session::SHUTDOWN_WRITE_WAIT)) {
        tracing::warn!("a file save was still unfinished at exit");
    }
    let _guard = services::prefs_write_lock();
    let prefs = s.ui.prefs.get_untracked();
    let path = s.config.prefs_path();
    
    flush_before_exit(path.as_deref(), &prefs, || {
        // Demo data is never written to the cache.
        if s.demo.is_none()
            && let Err(e) = s.rt.block_on(s.client.flush_cache()) {
                tracing::warn!("final cache write failed: {e}");
            }
        s.client.stop();
    })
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
mod shutdown_tests {
    /// Set in the child process of [`fr_l31_1_closing_an_editor_keeps_the_app_and_the_last_window_runs_shutdown`]:
    /// the data folder its services use.
    const CHILD_DIR: &str = "EMBER_TEST_CLOSE_EDITOR_DIR";
    /// What the child prints once closing the editor has returned.
    const STILL_RUNNING: &str = "still running after the editor closed";

    /// The child half: services on their own data folder, an editor window open in the shell,
    /// a pref changed in memory only, then 에디터 닫기, which closes that window and returns.
    /// The process then ends the way the launch ends it when its last window closes.
    #[test]
    #[ignore = "run by fr_l31_1_closing_an_editor_keeps_the_app_and_the_last_window_runs_shutdown in a child process"]
    fn fr_l31_1_child_closes_an_editor_then_its_last_window() {
        let Ok(dir) = std::env::var(CHILD_DIR) else { return };
        let data = std::path::PathBuf::from(dir);
        let config = crate::app::config::AppConfig::from_values(Some("http://127.0.0.1:9".to_string()), Some(data), None);
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let client = rt.block_on(crate::core::Client::new(config.client_config())).unwrap();
        let initial_prefs = crate::app::prefs::Prefs::default();
        let s = crate::app::services::install(crate::app::services::Services {
            config,
            rt,
            client,
            demo: None,
            outbox: std::sync::Arc::new(std::sync::Mutex::new(crate::app::model::Outbox::default())),
            ui: crate::app::ui::coexist::SharedUi::new(initial_prefs.clone()),
            initial_prefs,
        });
        s.ui.open_editor("ember".into(), "/work/ember".into());
        // In memory only (`update_prefs` would save at once): only the exit path writes it.
        let mut prefs = s.ui.prefs.get_untracked();
        prefs.keymap = crate::app::ui::keymap::Keymap::JetBrains;
        s.ui.prefs.set(prefs);
        let key = s.ui.editors.get_untracked()[0].key;
        s.ui.close_editor_key(key);
        assert!(s.ui.editors.get_untracked().is_empty());
        eprintln!("{STILL_RUNNING}");
        std::process::exit(crate::app::shutdown());
    }

    #[test]
    fn fr_l31_1_closing_an_editor_keeps_the_app_and_the_last_window_runs_shutdown() {
        let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::tempdir_in(scratch).unwrap();
        // The libtest name is the module path without the crate name (`app::shutdown_tests::...`
        // since the client crates merged), so derive it rather than hard-code it.
        let module = module_path!().split_once("::").map_or(module_path!(), |(_, rest)| rest);
        let child = format!("{module}::fr_l31_1_child_closes_an_editor_then_its_last_window");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", child.as_str(), "--include-ignored", "--nocapture"])
            .env(CHILD_DIR, dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "the child did not exit cleanly: {:?}\n{stderr}", out.status);
        assert!(stderr.contains(STILL_RUNNING), "closing the editor ended the process: {stderr}");
        let saved = crate::app::prefs::load(&dir.path().join("prefs.json"));
        assert_eq!(saved.keymap, crate::app::ui::keymap::Keymap::JetBrains, "prefs were not flushed at exit");
    }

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
        let gallery = source.split("fn open_window()").nth(1).unwrap().split("} else {").next().unwrap();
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
