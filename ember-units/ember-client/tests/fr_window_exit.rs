//! The window tests that end a process the way the app ends it (SPEC FR-L31.1, FR-P8 (3)).
//!
//! `harness = false`: each case has a parent half, run by `cargo test`, and a child half that
//! installs the app's services, works the windows and then calls `ember_client::app::shutdown()`
//! and `process::exit`, which no libtest case may do in the test process. The parent runs this
//! same binary again with `EMBER_TEST_WINDOW_CHILD` naming the child, and checks what the child
//! printed and left on disk. The child runs on the process's main thread, as the window loop does.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use compose_rust::protocol::{decode_batch, HostEvent, Mutation, PropertyValue};
use compose_rust::schema::{EventPayload, PropertyKind, Window};
use ember_client::app;
use ember_client::app::ide::{VSCODE_WINDOW_ARG, VSCODE_WINDOW_TICKET_ENV, WEBVIEW_USER_CLOSED_EXIT_CODE, WINDOW_ALREADY_OPEN_EXIT_CODE};
use ember_client::app::key_problem::{Cause, KeyProblem};
use ember_client::app::question::{ask_with, read_question, Answer, Question, ASK_ARG};
use ember_client::app::editor_backup::{hold_marker, live_marker_name, marker_is_live, BackupKey};
use ember_client::app::open_windows::{hold_instance, load, record_in, WindowEntry, WindowKind, OPEN_WINDOWS_FILE};

/// Names the child half to run, in the child process.
const CHILD: &str = "EMBER_TEST_WINDOW_CHILD";
/// The child's data folder.
const CHILD_DIR: &str = "EMBER_TEST_WINDOW_DIR";
/// What the FR-L31.1 child prints once closing the editor has returned.
const STILL_RUNNING: &str = "still running after the editor closed";
/// What the FR-P8 child prints once the user's close is in the record.
const P8_CLOSED: &str = "the user's close is recorded";

const L31_1_CHILD: &str = "fr_l31_1_child_closes_an_editor_then_its_last_window";
/// Stands in for `ember-ide-webview` under a real `ember-app --vscode-window` helper.
const P8_WINDOW: &str = "fr_p8_windows_child_stands_in_for_the_vscode_window";
const P8_CHILD: &str = "fr_p8_windows_child_opens_two_closes_one_then_exits";

/// Answers the question it reads, in place of a window with buttons.
const P8_ANSWER: &str = "fr_p8_windows_child_answers_the_question";
/// Holds what a running app holds, until it is killed.
const P8_RUNNING: &str = "fr_p8_windows_child_runs_until_it_is_killed";
/// A program that app started, which stays when the app is killed.
const P8_OUTLIVES: &str = "fr_p8_windows_child_outlives_its_app";

/// Stands in for `ember-web-window`.
const P8_WEB: &str = "fr_p8_windows_child_stands_in_for_the_web_window";

/// Draws 메인 서버 설정 and prints whether each 연결 can be pressed.
const L44_4_SHEET: &str = "fr_l44_4_child_draws_the_setup_sheet";
/// Starts the app on what is saved, up to its window.
const L44_4_START: &str = "fr_l44_4_child_starts_on_the_saved_choice";

type Case = (&'static str, fn());

const CASES: &[Case] = &[
    ("fr_l31_1_closing_an_editor_keeps_the_app_and_the_last_window_runs_shutdown", fr_l31_1_closing_an_editor_keeps_the_app_and_the_last_window_runs_shutdown),
    ("fr_p8_windows_open_writes_user_close_removes_and_exit_keeps", fr_p8_windows_open_writes_user_close_removes_and_exit_keeps),
    ("fr_p8_windows_a_window_left_open_is_not_opened_twice", fr_p8_windows_a_window_left_open_is_not_opened_twice),
    ("fr_p8_windows_a_start_right_after_a_kill_opens_the_window_again", fr_p8_windows_a_start_right_after_a_kill_opens_the_window_again),
    ("fr_p8_windows_a_window_opens_again_on_its_port", fr_p8_windows_a_window_opens_again_on_its_port),
    ("fr_p8_windows_a_window_ends_with_the_app_once_its_text_is_kept", fr_p8_windows_a_window_ends_with_the_app_once_its_text_is_kept),
    ("fr_p8_windows_a_question_is_gone_once_it_is_answered", fr_p8_windows_a_question_is_gone_once_it_is_answered),
    ("fr_p8_windows_a_killed_app_is_finished_at_once", fr_p8_windows_a_killed_app_is_finished_at_once),
    ("fr_l44_4_connect_is_disabled_while_the_environment_names_the_server", fr_l44_4_connect_is_disabled_while_the_environment_names_the_server),
    ("fr_l44_4_a_saved_local_choice_starts_with_no_demo_source", fr_l44_4_a_saved_local_choice_starts_with_no_demo_source),
];

fn main() {
    if let Ok(child) = std::env::var(CHILD) {
        let dir = PathBuf::from(std::env::var(CHILD_DIR).expect("the child's data folder"));
        match child.as_str() {
            L31_1_CHILD => fr_l31_1_child_closes_an_editor_then_its_last_window(dir),
            P8_CHILD => fr_p8_windows_child_opens_two_closes_one_then_exits(dir),
            P8_WINDOW => fr_p8_windows_child_stands_in_for_the_vscode_window(dir),
            P8_ANSWER => fr_p8_windows_child_answers_the_question(dir),
            P8_RUNNING => fr_p8_windows_child_runs_until_it_is_killed(dir),
            P8_OUTLIVES => fr_p8_windows_child_outlives_its_app(dir),
            P8_WEB => fr_p8_windows_child_stands_in_for_the_web_window(dir),
            L44_4_SHEET => fr_l44_4_child_draws_the_setup_sheet(dir),
            L44_4_START => fr_l44_4_child_starts_on_the_saved_choice(dir),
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

/// As [`run_child`], with `vars` as the only app settings in its environment.
fn run_child_with(child: &str, dir: &Path, vars: &[(&str, &str)]) -> String {
    let mut cmd = ember_platform::test_support::ember_program(std::env::current_exe().unwrap());
    for (name, _) in std::env::vars_os() {
        // `ember_program` set this one.
        if name.to_string_lossy().starts_with("EMBER_") && name != "EMBER_KEYSTORE" {
            cmd.env_remove(name);
        }
    }
    let out = cmd.env(CHILD, child).env(CHILD_DIR, dir).env("EMBER_DATA_DIR", dir).envs(vars.iter().copied()).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{child} with {vars:?} ended with {:?}\n{stderr}", out.status);
    stderr
}

/// FR-L44.4: with `EMBER_SERVER_PEER` or `EMBER_SERVER_URL` set, no 연결 of 메인 서버 설정 can be
/// pressed and the sheet says why.
fn fr_l44_4_connect_is_disabled_while_the_environment_names_the_server() {
    let sheet = |vars: &[(&str, &str)]| run_child_with(L44_4_SHEET, scratch_dir().path(), vars);
    // This computer's server, which answered, and the typed address.
    let free = sheet(&[]);
    assert!(free.contains("connect [true, true] fixed false"), "{free}");
    for name in ["EMBER_SERVER_PEER", "EMBER_SERVER_URL"] {
        let fixed = sheet(&[(name, "http://127.0.0.1:9")]);
        assert!(fixed.contains("connect [false, false] fixed true"), "{name}: {fixed}");
    }
}

fn fr_l44_4_child_draws_the_setup_sheet(data: PathBuf) {
    let s = install(data);
    s.ui.local_server.set(app::account::LocalServer::Running);
    let mut host = compose_rust::Host::new(|| Box::new(compose_rust::Recomposer::new(app::ui::cr::account::SetupContent)));
    let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
    let named = |text: &str| -> Vec<u32> {
        batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::Text, value: PropertyValue::String(s) } if *s == text => Some(*node_id),
                _ => None,
            })
            .collect()
    };
    let enabled: Vec<bool> = named(app::account::CONNECT)
        .into_iter()
        .filter_map(|button| {
            batch.iter().find_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::Enabled, value: PropertyValue::Bool(on) } if *node_id == button => Some(*on),
                _ => None,
            })
        })
        .collect();
    eprintln!("connect {enabled:?} fixed {}", !named(app::account::ENV_FIXED).is_empty());
    std::process::exit(0);
}

/// FR-L44.4: the start after 연결 of this computer's server has no demo source; without a choice it
/// has one.
fn fr_l44_4_a_saved_local_choice_starts_with_no_demo_source() {
    let dir = scratch_dir();
    let none = run_child_with(L44_4_START, dir.path(), &[]);
    assert!(none.contains("demo true"), "{none}");
    let mut prefs = app::prefs::Prefs::default();
    app::account::Choice::Local.apply(&mut prefs);
    app::prefs::save(&dir.path().join("prefs.json"), &prefs).unwrap();
    let local = run_child_with(L44_4_START, dir.path(), &[]);
    assert!(local.contains(&format!("demo false at {}", app::config::DEFAULT_SERVER_URL)), "{local}");
}

/// The app's own start, as a process beside the shell: it reads the prefs and builds the client,
/// and opens no push connection, so nothing is asked of a server on this computer.
fn fr_l44_4_child_starts_on_the_saved_choice(_data: PathBuf) {
    if let Err(problem) = app::prepare_as(app::config::AppPlatform::Desktop, true) {
        panic!("no device key: {}", problem.detail);
    }
    let s = app::services::services();
    eprintln!("demo {} at {}", s.demo.is_some(), s.config.server_url);
    std::process::exit(0);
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

/// One line per VS Code window that opened, in the data folder.
const OPENED: &str = "opened-windows.txt";
/// The user closes the open window once this file is there.
const USER_CLOSES: &str = "user-closes";
/// The page address of each window that opened, a line each.
const URLS: &str = "window-urls.txt";
/// What the helper told its window, a line each.
const TOLD: &str = "window-messages.txt";
/// The stand-in's unsaved text is kept once this file is there, so it may end with the app.
const TEXT_KEPT: &str = "text-kept";
/// How long a helper has to open its window or to end.
const HELPER_TIME: Duration = Duration::from_secs(60);

/// The window's half: it says that it opened, then stays until the user closes it or its helper
/// ends (the helper holds the other end of its stdin), as `ember-ide-webview` does. After the end
/// of the app it goes once its text is kept.
fn fr_p8_windows_child_stands_in_for_the_vscode_window(dir: PathBuf) {
    use std::io::{BufRead, Write};
    let append = |name: &str, line: &str| {
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(name)).unwrap();
        writeln!(file, "{line}").unwrap();
    };
    append(URLS, &std::env::var("EMBER_IDE_WEBVIEW_URL").expect("the window's page"));
    let mut opened = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(OPENED)).unwrap();
    writeln!(opened, "{}", std::process::id()).unwrap();
    let told = dir.join(TOLD);
    let kept = dir.join(TEXT_KEPT);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&told).unwrap();
            writeln!(file, "{line}").unwrap();
            if line == "app-ended" {
                let kept = kept.clone();
                std::thread::spawn(move || {
                    while !kept.exists() {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    std::process::exit(0);
                });
            }
        }
        std::process::exit(0);
    });
    while !dir.join(USER_CLOSES).exists() {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::process::exit(WEBVIEW_USER_CLOSED_EXIT_CODE);
}

/// A real `ember-app --vscode-window` process on one window, ended with the test.
struct Helper(Child);

impl Helper {
    fn start(dir: &Path) -> Self {
        Self::start_with(dir, &[], Stdio::null())
    }

    fn start_with(dir: &Path, flags: &[&str], stdin: Stdio) -> Self {
        let mut cmd = ember_platform::test_support::ember_program(env!("CARGO_BIN_EXE_ember-app"));
        for (name, _) in std::env::vars_os() {
            // `ember_program` set this one.
            if name.to_string_lossy().starts_with("EMBER_") && name != "EMBER_KEYSTORE" {
                cmd.env_remove(name);
            }
        }
        let child = cmd
            .args([VSCODE_WINDOW_ARG, "--relay-path", "/api/computers/node-a/ide/relay/l1"])
            .args(["--server-url", "http://127.0.0.1:9", "--ose-path", "/ide/ose/"])
            .args(["--computer", "node-a", "--project", "alpha", "--folder", "/a"])
            .args(flags)
            .env(VSCODE_WINDOW_TICKET_ENV, "tk-v1")
            .env("EMBER_DATA_DIR", dir)
            .env("EMBER_SERVER_URL", "http://127.0.0.1:9")
            .env("EMBER_IDE_WEBVIEW_BIN", std::env::current_exe().unwrap())
            .env(CHILD, P8_WINDOW)
            .env(CHILD_DIR, dir)
            .stdin(stdin)
            .spawn()
            .unwrap();
        Helper(child)
    }

    /// Waits until `windows` windows have opened in all.
    fn wait_opened(&mut self, dir: &Path, windows: usize) {
        let started = Instant::now();
        while opened(dir) < windows {
            if let Some(status) = self.0.try_wait().unwrap() {
                panic!("the helper ended with {status} and opened no window");
            }
            assert!(started.elapsed() < HELPER_TIME, "the helper opened no window");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits for its end; opening one more window than `windows` fails at once.
    fn wait_end(&mut self, dir: &Path, windows: usize) -> ExitStatus {
        let started = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(opened(dir) <= windows, "the helper opened a second window");
            assert!(started.elapsed() < HELPER_TIME, "the helper did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.kill();
    }
}

/// How many windows opened so far.
fn opened(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join(OPENED)).map_or(0, |s| s.lines().count())
}

/// FR-P8 (3), #1578: a helper left by an earlier run shows the window, so a second helper of the
/// same window opens nothing, says so with its exit code and leaves the record as it was. A helper
/// that was killed blocks nothing, and a user's close still forgets the window.
fn fr_p8_windows_a_window_left_open_is_not_opened_twice() {
    let dir = scratch_dir();
    let dir = dir.path();
    let record = dir.join(OPEN_WINDOWS_FILE);
    let entry = WindowEntry {
        kind: WindowKind::Vscode,
        computer: "node-a".into(),
        project: "alpha".into(),
        folder: "/a".into(),
        session: "s-a".into(),
        opened_at_ms: 1,
    };
    record_in(&record, entry.clone()).unwrap();

    let mut left_open = Helper::start(dir);
    left_open.wait_opened(dir, 1);
    let second = Helper::start(dir).wait_end(dir, 1);
    assert_eq!(second.code(), Some(WINDOW_ALREADY_OPEN_EXIT_CODE));
    assert_eq!(opened(dir), 1, "the second helper opened no window");
    assert_eq!(load(&record).windows, std::slice::from_ref(&entry), "the open window stays recorded");
    assert!(left_open.0.try_wait().unwrap().is_none(), "the first window is still open");
    wait_told(dir, &["show"]);

    left_open.kill();
    let mut again = Helper::start(dir);
    again.wait_opened(dir, 2);
    assert_eq!(load(&record).windows, [entry], "a killed helper forgets nothing");
    std::fs::write(dir.join(USER_CLOSES), "").unwrap();
    assert_eq!(again.wait_end(dir, 2).code(), Some(WEBVIEW_USER_CLOSED_EXIT_CODE));
    assert!(load(&record).windows.is_empty(), "the user's close forgets the window");
}

fn lines(dir: &Path, name: &str) -> Vec<String> {
    std::fs::read_to_string(dir.join(name)).unwrap_or_default().lines().map(str::to_owned).collect()
}

/// Waits until the window was told exactly `messages`.
fn wait_told(dir: &Path, messages: &[&str]) {
    let started = Instant::now();
    while lines(dir, TOLD) != messages {
        assert!(started.elapsed() < HELPER_TIME, "the window was told {:?}, not {messages:?}", lines(dir, TOLD));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// FR-P8 (3), #1579: the backup of unsaved text belongs to the window's address, so a window comes
/// back on the same one, after a crash and after a user's close.
fn fr_p8_windows_a_window_opens_again_on_its_port() {
    let dir = scratch_dir();
    let dir = dir.path();
    let mut first = Helper::start(dir);
    first.wait_opened(dir, 1);
    first.kill();
    let mut second = Helper::start(dir);
    second.wait_opened(dir, 2);
    std::fs::write(dir.join(USER_CLOSES), "").unwrap();
    assert_eq!(second.wait_end(dir, 2).code(), Some(WEBVIEW_USER_CLOSED_EXIT_CODE));
    std::fs::remove_file(dir.join(USER_CLOSES)).unwrap();
    let mut third = Helper::start(dir);
    third.wait_opened(dir, 3);

    let origins: Vec<String> = lines(dir, URLS).iter().map(|url| url.split("/ide/").next().unwrap().to_owned()).collect();
    assert_eq!(origins.len(), 3, "{origins:?}");
    assert!(origins.iter().all(|o| *o == origins[0]), "one window, one origin: {origins:?}");
    let port: u16 = origins[0].strip_prefix("http://127.0.0.1:").unwrap().parse().unwrap();
    assert!(app::window_port::PORTS.contains(&port), "{port}");
}

/// FR-P8 (3), #1579: when the app ends for any reason, its helper tells the window and waits. The
/// window goes once its text is kept, and stays recorded for the next start.
fn fr_p8_windows_a_window_ends_with_the_app_once_its_text_is_kept() {
    let dir = scratch_dir();
    let dir = dir.path();
    let record = dir.join(OPEN_WINDOWS_FILE);
    let entry = WindowEntry {
        kind: WindowKind::Vscode,
        computer: "node-a".into(),
        project: "alpha".into(),
        folder: "/a".into(),
        session: "s-a".into(),
        opened_at_ms: 1,
    };
    record_in(&record, entry.clone()).unwrap();
    let mut helper = Helper::start_with(dir, &["--end-with-app"], Stdio::piped());
    helper.wait_opened(dir, 1);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(lines(dir, TOLD), Vec::<String>::new(), "nothing is said while the app runs");

    drop(helper.0.stdin.take());
    wait_told(dir, &["app-ended"]);
    std::thread::sleep(Duration::from_millis(300));
    assert!(helper.0.try_wait().unwrap().is_none(), "the window stays while its text is not kept");
    std::fs::write(dir.join(TEXT_KEPT), "").unwrap();
    assert_eq!(helper.wait_end(dir, 1).code(), Some(0), "not a user's close");
    assert_eq!(load(&record).windows, [entry], "it opens again at the next start");
}

/// FR-P8 (3), #1667: a start right after a kill finds the window of the killed run still closing. It
/// opens the window once that one is gone, and not when the user closed it there.
fn fr_p8_windows_a_start_right_after_a_kill_opens_the_window_again() {
    for user_closes in [false, true] {
        let dir = scratch_dir();
        let dir = dir.path();
        let record = dir.join(OPEN_WINDOWS_FILE);
        let entry = WindowEntry {
            kind: WindowKind::Vscode,
            computer: "node-a".into(),
            project: "alpha".into(),
            folder: "/a".into(),
            session: "s-a".into(),
            opened_at_ms: 1,
        };
        record_in(&record, entry.clone()).unwrap();
        let mut closing = Helper::start_with(dir, &["--end-with-app"], Stdio::piped());
        closing.wait_opened(dir, 1);
        drop(closing.0.stdin.take());
        wait_told(dir, &["app-ended"]);

        // The new run's helper has found the old window once it asks for it to be shown.
        let mut next = Helper::start(dir);
        wait_told(dir, &["app-ended", "show"]);
        assert!(next.0.try_wait().unwrap().is_none(), "it waits for the closing window");
        assert_eq!(opened(dir), 1);
        if user_closes {
            std::fs::write(dir.join(USER_CLOSES), "").unwrap();
            assert_eq!(closing.wait_end(dir, 1).code(), Some(WEBVIEW_USER_CLOSED_EXIT_CODE));
            assert_eq!(next.wait_end(dir, 1).code(), Some(WINDOW_ALREADY_OPEN_EXIT_CODE));
            assert!(load(&record).windows.is_empty(), "the user closed it");
        } else {
            std::fs::write(dir.join(TEXT_KEPT), "").unwrap();
            assert_eq!(closing.wait_end(dir, 2).code(), Some(0));
            next.wait_opened(dir, 2);
            assert_eq!(load(&record).windows, [entry]);
        }
    }
}

/// The file whose lock the question's process holds while it runs.
const ASKING: &str = "asking";

fn fr_p8_windows_child_answers_the_question(dir: PathBuf) {
    let asking = std::fs::File::create(dir.join(ASKING)).unwrap();
    asking.try_lock().expect("one question at a time");
    std::process::exit(match read_question(std::io::stdin().lock()).unwrap() {
        Question::PortTaken(1) => Answer::Retry.exit_code(),
        Question::PortTaken(2) => Answer::AnyPort.exit_code(),
        Question::PortTaken(_) => 101,
        Question::Key(problem) if problem == locked_key() => Answer::Retry.exit_code(),
        Question::Key(_) => Answer::Leave.exit_code(),
    });
}

fn locked_key() -> KeyProblem {
    KeyProblem { cause: Cause::Refused, detail: "잠김: \"키\"".into(), marker: Some("/data/device key".into()) }
}

/// FR-P8 (3), #1612: a question reaches the process that shows it as it was asked, its answer comes
/// back, and that process has ended by then, so nothing of it stays while the VS Code window is
/// open. A question that ended without an answer is an error, not a choice.
fn fr_p8_windows_a_question_is_gone_once_it_is_answered() {
    let dir = scratch_dir();
    let ask = |question: Question| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.arg(ASK_ARG).env(CHILD, P8_ANSWER).env(CHILD_DIR, dir.path());
        let answer = ask_with(command, &question);
        std::fs::File::open(dir.path().join(ASKING)).unwrap().try_lock().expect("the question's process has ended");
        answer
    };
    assert_eq!(ask(Question::PortTaken(1)).unwrap(), Answer::Retry);
    assert_eq!(ask(Question::PortTaken(2)).unwrap(), Answer::AnyPort);
    assert_eq!(ask(Question::Key(locked_key())).unwrap(), Answer::Retry);
    assert_eq!(ask(Question::Key(KeyProblem { marker: None, ..locked_key() })).unwrap(), Answer::Leave);
    assert!(ask(Question::PortTaken(3)).is_err());
}

/// What the child of the next test writes once it holds its locks.
const HOLDS: &str = "holds";
/// There while the program that outlives the app runs, and what ends it.
const OUTLIVES: &str = "outlives";
const DONE: &str = "done";
/// There once the web screen's window runs, and once it has ended.
const WEB_OPEN: &str = "web-open";
const WEB_ENDED: &str = "web-ended";

/// Stays until the app lets go of its stdin, as `ember-web-window` does.
fn fr_p8_windows_child_stands_in_for_the_web_window(dir: PathBuf) {
    std::fs::write(dir.join(WEB_OPEN), b"").unwrap();
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
    std::fs::write(dir.join(WEB_ENDED), b"").unwrap();
    std::process::exit(0);
}

fn fr_p8_windows_child_runs_until_it_is_killed(dir: PathBuf) {
    let _app = hold_instance(&dir).unwrap().expect("nobody else holds the lock");
    let _window = hold_marker(&dir, &BackupKey::new("local", "alpha", "/a"), 7).unwrap();
    let mut web = Command::new(std::env::current_exe().unwrap());
    web.env(CHILD, P8_WEB).env(CHILD_DIR, &dir);
    assert!(app::web_window::windows().start("w1", web, || {}, |_| {}).unwrap());
    // A program the app started outlives it, as the VS Code window's helper can. It must not keep
    // the app's locks, nor the pipe of the web screen's window, which was open before.
    let _outlives = Helper(
        Command::new(std::env::current_exe().unwrap()).env(CHILD, P8_OUTLIVES).env(CHILD_DIR, &dir).stdin(Stdio::null()).spawn().unwrap(),
    );
    std::fs::write(dir.join(HOLDS), b"").unwrap();
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// Runs until the test writes [`DONE`], and for no longer than a minute.
fn fr_p8_windows_child_outlives_its_app(dir: PathBuf) {
    let started = Instant::now();
    std::fs::write(dir.join(OUTLIVES), b"").unwrap();
    while dir.exists() && !dir.join(DONE).exists() && started.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_file(dir.join(OUTLIVES));
    std::process::exit(0);
}

/// FR-P8 (3), FR-L31.6a, #1613: an app started right after another one was killed is the one that
/// opens the windows again, and takes over the unsaved text of the killed app's windows. The window of a
/// web screen ends with the killed app.
fn fr_p8_windows_a_killed_app_is_finished_at_once() {
    let dir = scratch_dir();
    let marker = dir.path().join(live_marker_name(&BackupKey::new("local", "alpha", "/a"), 7));
    let mut app = Helper(
        Command::new(std::env::current_exe().unwrap()).env(CHILD, P8_RUNNING).env(CHILD_DIR, dir.path()).stdin(Stdio::null()).spawn().unwrap(),
    );
    let started = Instant::now();
    while ![HOLDS, OUTLIVES, WEB_OPEN].iter().all(|name| dir.path().join(name).exists()) {
        assert!(app.0.try_wait().unwrap().is_none(), "the child ended by itself");
        assert!(started.elapsed() < HELPER_TIME, "the child holds nothing");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(hold_instance(dir.path()).unwrap().is_none(), "the app runs");
    assert!(marker_is_live(&marker), "its window runs");
    assert!(!dir.path().join(WEB_ENDED).exists(), "its web screen is open");
    app.kill();
    while !dir.path().join(WEB_ENDED).exists() {
        assert!(started.elapsed() < HELPER_TIME, "the web screen's window outlived the app");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(dir.path().join(OUTLIVES).exists(), "the program it started still runs");
    assert!(hold_instance(dir.path()).unwrap().is_some(), "the next app opens the windows");
    assert!(!marker_is_live(&marker), "the next app takes over the text");
    std::fs::write(dir.path().join(DONE), b"").unwrap();
    while dir.path().join(OUTLIVES).exists() {
        assert!(started.elapsed() < HELPER_TIME, "the program it started did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
}
