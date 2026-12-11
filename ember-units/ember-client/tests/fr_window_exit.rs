//! The window tests that end a process the way the app ends it (SPEC FR-L31.1, FR-P8 (3)).
//!
//! `harness = false`: each case has a parent half, run by `cargo test`, and a child half that
//! installs the app's services, works the windows and then calls `ember_client::app::shutdown()`
//! and `process::exit`, which no libtest case may do in the test process. The parent runs this
//! same binary again with `EMBER_TEST_WINDOW_CHILD` naming the child, and checks what the child
//! printed and left on disk. The child runs on the process's main thread, as the window loop does.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use compose_rust::protocol::{decode_batch, HostEvent, Mutation, PropertyValue};
use compose_rust::schema::{EventPayload, PropertyKind, Window};
use ember_client::app;
use ember_client::app::open_windows::{load, WindowKind, OPEN_WINDOWS_FILE};

/// Names the child half to run, in the child process.
const CHILD: &str = "EMBER_TEST_WINDOW_CHILD";
/// The child's data folder.
const CHILD_DIR: &str = "EMBER_TEST_WINDOW_DIR";
/// What the FR-L31.1 child prints once closing the editor has returned.
const STILL_RUNNING: &str = "still running after the editor closed";
/// What the FR-P8 child prints once the user's close is in the record.
const P8_CLOSED: &str = "the user's close is recorded";

const L31_1_CHILD: &str = "fr_l31_1_child_closes_an_editor_then_its_last_window";
const P8_CHILD: &str = "fr_p8_windows_child_opens_two_closes_one_then_exits";

type Case = (&'static str, fn());

const CASES: &[Case] = &[
    ("fr_l31_1_closing_an_editor_keeps_the_app_and_the_last_window_runs_shutdown", fr_l31_1_closing_an_editor_keeps_the_app_and_the_last_window_runs_shutdown),
    ("fr_p8_windows_open_writes_user_close_removes_and_exit_keeps", fr_p8_windows_open_writes_user_close_removes_and_exit_keeps),
];

fn main() {
    if let Ok(child) = std::env::var(CHILD) {
        let dir = PathBuf::from(std::env::var(CHILD_DIR).expect("the child's data folder"));
        match child.as_str() {
            L31_1_CHILD => fr_l31_1_child_closes_an_editor_then_its_last_window(dir),
            P8_CHILD => fr_p8_windows_child_opens_two_closes_one_then_exits(dir),
            other => panic!("no child half named {other}"),
        }
        unreachable!("a child half ends its process");
    }
    // Arguments that are not flags filter by name, as libtest does.
    let filters: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
    for (name, case) in CASES {
        if !filters.is_empty() && !filters.iter().any(|f| name.contains(f.as_str())) {
            continue;
        }
        eprintln!("test {name} ...");
        case();
        eprintln!("test {name} ... ok");
    }
}

/// Runs `child` in a fresh process of this binary on `dir`.
fn run_child(child: &str, dir: &Path) -> (std::process::ExitStatus, String) {
    let out = Command::new(std::env::current_exe().unwrap())
        .env(CHILD, child)
        .env(CHILD_DIR, dir)
        .output()
        .unwrap();
    (out.status, String::from_utf8_lossy(&out.stderr).into_owned())
}

fn scratch_dir() -> tempfile::TempDir {
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    tempfile::tempdir_in(scratch).unwrap()
}

/// The app's services on `data`, with a server (not the demo) that is never reached.
fn install(data: PathBuf) -> &'static app::services::Services {
    let config = app::config::AppConfig::from_values(Some("http://127.0.0.1:9".to_string()), Some(data), None);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let client = rt.block_on(ember_client::core::Client::new(config.client_config())).unwrap();
    let initial_prefs = app::prefs::Prefs::default();
    app::services::install(app::services::Services {
        config,
        rt,
        client,
        demo: None,
        outbox: Arc::new(Mutex::new(app::model::Outbox::default())),
        ui: app::ui::coexist::SharedUi::new(initial_prefs.clone()),
        initial_prefs,
    })
}

/// The child half of FR-L31.1: an editor window open in the shell, a pref changed in memory
/// only, then 에디터 닫기, which closes that window and returns. The process then ends the way
/// the launch ends it when its last window closes.
fn fr_l31_1_child_closes_an_editor_then_its_last_window(data: PathBuf) {
    let s = install(data);
    s.ui.open_editor("ember".into(), "/work/ember".into());
    // In memory only (`update_prefs` would save at once): only the exit path writes it.
    let mut prefs = s.ui.prefs.get_untracked();
    prefs.keymap = app::ui::keymap::Keymap::JetBrains;
    s.ui.prefs.set(prefs);
    let key = s.ui.editors.get_untracked()[0].key;
    s.ui.close_editor_key(key);
    assert!(s.ui.editors.get_untracked().is_empty());
    eprintln!("{STILL_RUNNING}");
    std::process::exit(app::shutdown());
}

fn fr_l31_1_closing_an_editor_keeps_the_app_and_the_last_window_runs_shutdown() {
    let dir = scratch_dir();
    let (status, stderr) = run_child(L31_1_CHILD, dir.path());
    assert!(status.success(), "the child did not exit cleanly: {status:?}\n{stderr}");
    assert!(stderr.contains(STILL_RUNNING), "closing the editor ended the process: {stderr}");
    let saved = app::prefs::load(&dir.path().join("prefs.json"));
    assert_eq!(saved.keymap, app::ui::keymap::Keymap::JetBrains, "prefs were not flushed at exit");
}

/// The main window's screen here: nothing in it.
fn blank_screen() {}

/// An editor's Dioxus tree here: one text naming the window it is in.
fn window_probe() -> dioxus_compose::Element {
    use dioxus_compose::prelude::*;
    let window = app::open_editors::current();
    let project = app::open_editors::editor_in(window).map(|e| e.target.project).unwrap_or_default();
    rsx! { Text { text: "editor {project} in {window}" } }
}

/// The desktop root with this file's screen and editor.
fn windows_root() {
    app::ui::cr::shell::ShellWindows(blank_screen, window_probe);
}

/// The child half of FR-P8 (3): the shell's windows composed, two editors opened (two windows,
/// each recorded), the first closed by its window's own close request (forgotten), then the
/// process ends the way the launch ends it, with the second still open.
fn fr_p8_windows_child_opens_two_closes_one_then_exits(data: PathBuf) {
    let s = install(data.clone());
    compose_rust::window::reset_window_size();
    let ui = &s.ui;
    let mut host = compose_rust::Host::new(dioxus_compose::composition_runtime(windows_root));
    host.set_window(Window::new().with_windows());
    let _ = host.rebuild().expect("rebuild");
    let path = data.join(OPEN_WINDOWS_FILE);
    assert!(load(&path).windows.is_empty(), "nothing is recorded before a window opens");

    let target = |project: &str, folder: &str, session: &str| app::ui::editor::EditorTarget {
        project: project.into(),
        folder: folder.into(),
        session: session.into(),
        computer: "node-a".into(),
        ticket: "tk-secret".into(),
        relay: "/api/computers/node-a/ide/relay/l1".into(),
        server_url: "http://srv.example:1".into(),
        ose_path: "/ide/ose/".into(),
        ..Default::default()
    };
    let a = ui.open_editor_target(target("alpha", "/a", "s-a"));
    let b = ui.open_editor_target(target("beta", "/b", "s-b"));
    let opened = decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode");
    let wa = app::open_editors::window_of(a).expect("the first editor's window");
    assert!(app::open_editors::window_of(b).is_some());
    let close_a = opened
        .iter()
        .find_map(|m| match m {
            Mutation::SetProp { node_id, property: PropertyKind::OnWindowCloseRequested, value: PropertyValue::Integer(h) }
                if *node_id == wa => Some(*h as u64),
            _ => None,
        })
        .expect("the editor's window takes close requests");

    // Each open is recorded at once, and nothing of how it connects.
    let record = load(&path);
    let shown: Vec<(WindowKind, &str, &str, &str, &str)> = record
        .windows
        .iter()
        .map(|e| (e.kind, e.computer.as_str(), e.project.as_str(), e.folder.as_str(), e.session.as_str()))
        .collect();
    assert_eq!(shown, [(WindowKind::Ember, "node-a", "alpha", "/a", "s-a"), (WindowKind::Ember, "node-a", "beta", "/b", "s-b")]);
    let text = std::fs::read_to_string(&path).unwrap();
    for secret in ["tk-secret", "/ide/relay/", "srv.example", "/ide/ose/"] {
        assert!(!text.contains(secret), "{secret} is in the record: {text}");
    }
    // Opening the first again brings it forward: still two entries.
    ui.open_editor_target(target("alpha", "/a", "s-a"));
    assert_eq!(load(&path).windows.len(), 2);

    // The user closes the first window.
    let (batch, _) = host.dispatch(HostEvent::new(wa, close_a, EventPayload::WindowCloseRequested)).expect("close request");
    let _ = decode_batch(batch).expect("decode");
    let _ = host.render_frame(32_000_000).expect("render");
    assert_eq!(app::open_editors::window_of(a), None);
    let left: Vec<String> = load(&path).windows.iter().map(|e| e.project.clone()).collect();
    assert_eq!(left, ["beta"], "only the closed window is forgotten");
    eprintln!("{P8_CLOSED}");
    // The composition goes before the process ends, as the window loop's does when it returns,
    // so no Dioxus tree outlives the thread-locals it reaches. Tearing the windows down is not a
    // user close, so the record keeps `beta`.
    drop(host);
    compose_rust::window::reset_window_size();
    assert_eq!(load(&path).windows.len(), 1, "tearing the windows down forgets nothing");
    std::process::exit(app::shutdown());
}

fn fr_p8_windows_open_writes_user_close_removes_and_exit_keeps() {
    let dir = scratch_dir();
    let (status, stderr) = run_child(P8_CHILD, dir.path());
    assert!(status.success(), "the child did not exit cleanly: {status:?}\n{stderr}");
    assert!(stderr.contains(P8_CLOSED), "the child did not get to its close: {stderr}");
    let record = load(&dir.path().join(OPEN_WINDOWS_FILE));
    let left: Vec<(&str, &str)> = record.windows.iter().map(|e| (e.project.as_str(), e.session.as_str())).collect();
    assert_eq!(left, [("beta", "s-b")], "the exit kept the window that was open");
}
