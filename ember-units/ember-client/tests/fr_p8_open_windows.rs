//! FR-P8 (3) (#1259): the record of the IDE and editor windows open on this device, and the plan
//! that opens them again at the next start. The file format, the upsert and the removal on a
//! user close, a bad file, the atomic owner-only write, the plan for each state of the server
//! connection and of the computer, the outcome of a reopen, and the single-instance lock. The
//! windows themselves are not opened here (`app::ui::cr::shell` tests drive the editor windows).

use std::path::Path;
use std::time::{Duration, SystemTime};

use ember_client::app::config::AppPlatform;
use ember_client::app::ide::{closed_by_user, WindowEnd, WEBVIEW_USER_CLOSED_EXIT_CODE};
use ember_client::app::open_windows::{
    after_launch, decode, encode, failed_notice, forget_in, hold_window_in, load, record_in, records, release_lock, reopen_plan, save, touch_lock, try_lock, AfterLaunch,
    LaunchError, LockOutcome, OpenWindows, Plan, ReadError, ReopenContext, Step, WindowEntry, WindowKey, WindowKind, COMPUTER_GONE, INSTANCE_LOCK_FILE,
    OPEN_WINDOWS_FILE, OPEN_WINDOWS_VERSION, UNAUTHORIZED_NOTICE,
};
use ember_client::app::ui::editor::EditorTarget;
use ember_client::core::api::ApiError;
use ember_client::core::state::{Computer, ConnectionState, Reachability};

/// A folder under the repository's `.scratch/` (nothing a test makes goes outside the repository).
fn scratch() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

fn entry(kind: WindowKind, computer: &str, project: &str, folder: &str) -> WindowEntry {
    WindowEntry {
        kind,
        computer: computer.into(),
        project: project.into(),
        folder: folder.into(),
        session: format!("s-{project}"),
        opened_at_ms: 1_800_000_000_000,
    }
}

fn computer(id: &str, reachability: Reachability) -> Computer {
    Computer { id: id.into(), name: id.into(), reachability, ..Default::default() }
}

const SHELL: ReopenContext = ReopenContext { desktop_shell: true, demo: false };

#[test]
fn fr_p8_windows_round_trip() {
    let dir = scratch();
    let path = dir.path().join(OPEN_WINDOWS_FILE);
    assert_eq!(OPEN_WINDOWS_FILE, "open-windows.json");
    assert_eq!(load(&path), OpenWindows::default(), "no file reads as empty");
    let windows = OpenWindows {
        version: OPEN_WINDOWS_VERSION,
        windows: vec![
            entry(WindowKind::Ember, "node-a", "alpha", "/a"),
            entry(WindowKind::Vscode, "node-b", "beta", "/b"),
            entry(WindowKind::Gateway, "", "gamma", "/c"),
        ],
    };
    save(&path, &windows).unwrap();
    assert_eq!(load(&path), windows);
    assert_eq!(decode(&encode(&windows)).unwrap(), windows);
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(value["version"], 1);
    let kinds: Vec<&str> = value["windows"].as_array().unwrap().iter().map(|w| w["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["ember", "vscode", "gateway"]);
}

/// The record names what a window shows and its session, never how it connects: no ticket,
/// relay route, server URL or editor server path, from an editor target or a VS Code launch.
#[test]
fn fr_p8_windows_no_secret_fields() {
    let target = EditorTarget {
        project: "alpha".into(),
        folder: "/a".into(),
        endpoint: "127.0.0.1:9000".into(),
        ose_path: "/ide/ose/".into(),
        ticket: "tk-secret".into(),
        server_url: "http://srv.example:8740".into(),
        computer: "node-a".into(),
        relay: "/api/computers/node-a/ide/relay/l1".into(),
        session: "s1".into(),
        vscode: true,
    };
    let from_editor = WindowEntry::of_editor(&target, 7);
    assert_eq!(
        from_editor,
        WindowEntry { kind: WindowKind::Ember, computer: "node-a".into(), project: "alpha".into(), folder: "/a".into(), session: "s1".into(), opened_at_ms: 7 }
    );
    let launch: ember_client::core::api::VsCodeLaunch = serde_json::from_value(serde_json::json!({
        "session": "s2", "project": "beta", "computer": "node-b", "computer_name": "studio",
        "folder": "/b", "server_url": "http://srv.example:8740",
        "ose": { "relay": "/api/computers/node-b/ide/relay/v1", "path": "/ide/ose/", "ticket": "tk-vscode" }
    }))
    .unwrap();
    let from_vscode = WindowEntry::of_vscode(&launch, 8);
    assert_eq!((from_vscode.kind, from_vscode.computer.as_str(), from_vscode.session.as_str()), (WindowKind::Vscode, "node-b", "s2"));

    let bytes = encode(&OpenWindows { version: OPEN_WINDOWS_VERSION, windows: vec![from_editor, from_vscode] });
    let text = String::from_utf8(bytes.clone()).unwrap();
    for secret in ["tk-secret", "tk-vscode", "ticket", "relay", "server_url", "srv.example", "ose_path", "/ide/ose/", "127.0.0.1:9000", "endpoint"] {
        assert!(!text.contains(secret), "{secret} is in the record: {text}");
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for w in value["windows"].as_array().unwrap() {
        let mut keys: Vec<&str> = w.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["computer", "folder", "kind", "opened_at_ms", "project", "session"]);
    }
    // A field this format does not have (a ticket written by hand) is not read, and is gone
    // after the next write.
    let dir = scratch();
    let path = dir.path().join(OPEN_WINDOWS_FILE);
    std::fs::write(
        &path,
        br#"{"version":1,"windows":[{"kind":"ember","computer":"c","project":"p","folder":"/f","session":"s","opened_at_ms":1,"ticket":"tk-hand"}]}"#,
    )
    .unwrap();
    assert_eq!(load(&path).windows.len(), 1);
    record_in(&path, entry(WindowKind::Ember, "c", "q", "/g")).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("tk-hand"));
}

/// One entry per window: the same kind, computer, project and folder replace the entry (a newer
/// session or time); any of them different is another window.
#[test]
fn fr_p8_windows_upsert() {
    let dir = scratch();
    let path = dir.path().join(OPEN_WINDOWS_FILE);
    record_in(&path, entry(WindowKind::Ember, "node-a", "alpha", "/a")).unwrap();
    let mut again = entry(WindowKind::Ember, "node-a", "alpha", "/a");
    again.session = "s-newer".into();
    again.opened_at_ms += 1;
    record_in(&path, again.clone()).unwrap();
    assert_eq!(load(&path).windows, [again.clone()]);
    for other in [
        entry(WindowKind::Vscode, "node-a", "alpha", "/a"),
        entry(WindowKind::Ember, "node-b", "alpha", "/a"),
        entry(WindowKind::Ember, "node-a", "other", "/a"),
        entry(WindowKind::Ember, "node-a", "alpha", "/sub"),
    ] {
        record_in(&path, other).unwrap();
    }
    assert_eq!(load(&path).windows.len(), 5);
    let mut windows = OpenWindows::default();
    windows.upsert(entry(WindowKind::Gateway, "c", "p", "/f"));
    windows.upsert(entry(WindowKind::Gateway, "c", "p", "/f"));
    assert_eq!(windows.windows.len(), 1);
}

/// A user close removes that window's entry only; closing one that is not recorded writes
/// nothing.
#[test]
fn fr_p8_windows_close_removes_only_that_entry() {
    let dir = scratch();
    let path = dir.path().join(OPEN_WINDOWS_FILE);
    let a = entry(WindowKind::Ember, "node-a", "alpha", "/a");
    let b = entry(WindowKind::Ember, "node-a", "beta", "/b");
    let c = entry(WindowKind::Vscode, "node-a", "alpha", "/a");
    for e in [&a, &b, &c] {
        record_in(&path, e.clone()).unwrap();
    }
    forget_in(&path, &a.key()).unwrap();
    assert_eq!(load(&path).windows, [b.clone(), c.clone()], "the VS Code window of the same folder stays");
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    forget_in(&path, &a.key()).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), before, "nothing to forget, nothing written");
    let missing = dir.path().join("none").join(OPEN_WINDOWS_FILE);
    forget_in(&missing, &a.key()).unwrap();
    assert!(!missing.exists());
}

/// A file that is not a record, or of another format, reads as empty, and the next open
/// replaces it.
#[test]
fn fr_p8_windows_bad_file_or_other_version_reads_empty() {
    let dir = scratch();
    let path = dir.path().join(OPEN_WINDOWS_FILE);
    for bad in [&b"not json"[..], b"{}", br#"{"version":1,"windows":[{"kind":"emacs"}]}"#, br#"{"version":1}"#] {
        std::fs::write(&path, bad).unwrap();
        assert!(matches!(decode(bad), Err(ReadError::Corrupt(_))), "{}", String::from_utf8_lossy(bad));
        assert_eq!(load(&path), OpenWindows::default());
    }
    let newer = br#"{"version":2,"windows":[{"anything":"else"}]}"#;
    std::fs::write(&path, newer).unwrap();
    assert_eq!(decode(newer), Err(ReadError::Version(2)));
    assert_eq!(load(&path), OpenWindows::default());
    record_in(&path, entry(WindowKind::Ember, "c", "p", "/f")).unwrap();
    assert_eq!(load(&path).windows.len(), 1);
}

#[test]
fn fr_p8_windows_atomic_0600() {
    let dir = scratch();
    let path = dir.path().join("data").join(OPEN_WINDOWS_FILE);
    record_in(&path, entry(WindowKind::Ember, "c", "p", "/f")).unwrap();
    record_in(&path, entry(WindowKind::Ember, "c", "q", "/g")).unwrap();
    let mut names: Vec<String> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    // The record and its lock file (which stays, as the record is replaced by a rename).
    let lock = format!("{OPEN_WINDOWS_FILE}.lock");
    assert_eq!(names, [OPEN_WINDOWS_FILE, lock.as_str()], "the temporary file is renamed, not left behind");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

/// The record is kept by the desktop app with a server only.
#[test]
fn fr_p8_windows_recorded_on_the_desktop_with_a_server_only() {
    assert!(records(AppPlatform::Desktop, false));
    assert!(!records(AppPlatform::Desktop, true), "the demo");
    assert!(!records(AppPlatform::Android, false));
    assert!(!records(AppPlatform::Ios, false));
}

/// What the reopen does for each state: an online computer (or none named) opens, an offline or
/// unprobed one waits, one missing from the list is dropped (with no list yet it waits); before
/// the connection nothing opens, and a refused token opens nothing.
#[test]
fn fr_p8_windows_reopen_plan_per_state() {
    let entries = vec![
        entry(WindowKind::Ember, "online", "a", "/a"),
        entry(WindowKind::Vscode, "offline", "b", "/b"),
        entry(WindowKind::Ember, "unknown", "c", "/c"),
        entry(WindowKind::Gateway, "gone", "d", "/d"),
        entry(WindowKind::Ember, "", "e", "/e"),
    ];
    let computers = vec![
        computer("online", Reachability::Online),
        computer("offline", Reachability::Offline),
        computer("unknown", Reachability::Unknown),
    ];
    let plan = reopen_plan(&entries, SHELL, &ConnectionState::Connected, &computers);
    assert_eq!(
        plan,
        Plan::Steps(vec![
            Step::Launch(entries[0].clone()),
            Step::Wait(entries[1].clone()),
            Step::Wait(entries[2].clone()),
            Step::Drop { entry: entries[3].clone(), reason: COMPUTER_GONE.into() },
            Step::Launch(entries[4].clone()),
        ])
    );
    // No computer list yet: a computer it does not name waits.
    let plan = reopen_plan(&entries[3..4], SHELL, &ConnectionState::Connected, &[]);
    assert_eq!(plan, Plan::Steps(vec![Step::Wait(entries[3].clone())]));
    // The computer comes online during the run: the entry that waited opens.
    let online_now = vec![computer("offline", Reachability::Online)];
    assert_eq!(reopen_plan(&entries[1..2], SHELL, &ConnectionState::Connected, &online_now), Plan::Steps(vec![Step::Launch(entries[1].clone())]));

    for waiting in [
        ConnectionState::Offline,
        ConnectionState::Connecting { attempt: 1 },
        ConnectionState::Reconnecting { attempt: 2, retry_in_ms: 1000, error: "refused".into() },
    ] {
        assert_eq!(reopen_plan(&entries, SHELL, &waiting, &computers), Plan::WaitForConnection, "{waiting:?}");
    }
    let refused = ConnectionState::Unauthorized { error: "bad token".into(), looked_in: Vec::new() };
    assert_eq!(reopen_plan(&entries, SHELL, &refused, &computers), Plan::Unauthorized);
    assert!(UNAUTHORIZED_NOTICE.ends_with("않았습니다"));
    // Nothing recorded: nothing to do, whatever the state.
    assert_eq!(reopen_plan(&[], SHELL, &ConnectionState::Connected, &computers), Plan::Nothing);
}

/// Android (one window), the demo and the `--vscode-window` helper or gallery reopen nothing.
#[test]
fn fr_p8_windows_android_and_demo_have_an_empty_plan() {
    let entries = vec![entry(WindowKind::Ember, "online", "a", "/a")];
    let computers = vec![computer("online", Reachability::Online)];
    for context in [
        ReopenContext { desktop_shell: false, demo: false },
        ReopenContext { desktop_shell: true, demo: true },
        ReopenContext { desktop_shell: false, demo: true },
    ] {
        assert!(!context.applies());
        assert_eq!(reopen_plan(&entries, context, &ConnectionState::Connected, &computers), Plan::Nothing, "{context:?}");
    }
    assert!(SHELL.applies());
}

/// A JetBrains Gateway hand-off is opened once at the next start, then forgotten: the start
/// after that has nothing to open.
#[test]
fn fr_p8_windows_gateway_reopened_once() {
    let dir = scratch();
    let path = dir.path().join(OPEN_WINDOWS_FILE);
    let gateway = entry(WindowKind::Gateway, "online", "a", "/a");
    let editor = entry(WindowKind::Ember, "online", "b", "/b");
    record_in(&path, gateway.clone()).unwrap();
    record_in(&path, editor.clone()).unwrap();
    let computers = vec![computer("online", Reachability::Online)];

    // First start: both open; the hand-off is forgotten, the editor (recorded again by its open) stays.
    let first = load(&path).windows;
    let Plan::Steps(steps) = reopen_plan(&first, SHELL, &ConnectionState::Connected, &computers) else { panic!("steps") };
    for step in steps {
        let Step::Launch(e) = step else { panic!("{step:?}") };
        if after_launch(e.kind, &Ok(())) == AfterLaunch::Forget {
            forget_in(&path, &e.key()).unwrap();
        }
    }
    assert_eq!(load(&path).windows, std::slice::from_ref(&editor));

    // Second start: the hand-off is not opened again.
    let second = load(&path).windows;
    let Plan::Steps(steps) = reopen_plan(&second, SHELL, &ConnectionState::Connected, &computers) else { panic!("steps") };
    assert_eq!(steps, [Step::Launch(editor)]);
}

/// What happens to an entry after its reopen: a 404 (session or computer gone) and a refusal
/// drop it with one notice; a refused token, a server or network failure and a local failure
/// keep it.
#[test]
fn fr_p8_windows_reopen_outcomes() {
    let status = |status: u16| ApiError::Status { status, message: format!("answered {status}"), code: None };
    assert_eq!(LaunchError::of_api(&status(404)), LaunchError::Gone("answered 404".into()));
    assert_eq!(LaunchError::of_api(&status(403)), LaunchError::Refused("answered 403".into()));
    assert_eq!(LaunchError::of_api(&status(409)), LaunchError::Refused("answered 409".into()));
    assert!(matches!(LaunchError::of_api(&status(502)), LaunchError::Transient(_)));
    assert!(matches!(LaunchError::of_api(&status(503)), LaunchError::Transient(_)));
    assert_eq!(LaunchError::of_api(&ApiError::Unauthorized("no".into())), LaunchError::Unauthorized);
    assert!(matches!(LaunchError::of_api(&ApiError::Peer("down".into())), LaunchError::Transient(_)));

    for kind in [WindowKind::Ember, WindowKind::Vscode, WindowKind::Gateway] {
        assert_eq!(after_launch(kind, &Err(LaunchError::Gone("x".into()))), AfterLaunch::Forget);
        assert_eq!(after_launch(kind, &Err(LaunchError::Refused("x".into()))), AfterLaunch::Forget);
        assert_eq!(after_launch(kind, &Err(LaunchError::Unauthorized)), AfterLaunch::Keep);
        assert_eq!(after_launch(kind, &Err(LaunchError::Transient("x".into()))), AfterLaunch::Keep);
        assert_eq!(after_launch(kind, &Err(LaunchError::Local("x".into()))), AfterLaunch::Keep);
    }
    assert_eq!(after_launch(WindowKind::Ember, &Ok(())), AfterLaunch::Keep);
    assert_eq!(after_launch(WindowKind::Vscode, &Ok(())), AfterLaunch::Keep);
    assert_eq!(after_launch(WindowKind::Gateway, &Ok(())), AfterLaunch::Forget);

    // One notice per round, in 합니다체, whatever the number of windows.
    assert_eq!(failed_notice(&[]), None);
    let one = failed_notice(&[(entry(WindowKind::Vscode, "c", "alpha", "/a"), "세션이 없습니다".into())]).unwrap();
    assert_eq!(one, "지난번에 열려 있던 VS Code 창(alpha)을 다시 열지 못했습니다: 세션이 없습니다");
    let two = failed_notice(&[
        (entry(WindowKind::Ember, "c", "alpha", "/a"), "x".into()),
        (entry(WindowKind::Gateway, "c", "beta", "/b"), "y".into()),
    ])
    .unwrap();
    assert_eq!(two, "지난번에 열려 있던 창 2개를 다시 열지 못했습니다: Ember 에디터 (alpha), JetBrains Gateway (beta)");
    assert!(!one.contains('\u{2014}') && !two.contains('\u{2014}'));
}

/// The VS Code window says a user close by its exit code, which the helper passes on; a quit or
/// the end of the helper is 0 and keeps the window recorded.
#[test]
fn fr_p8_windows_vscode_user_close_is_its_own_exit_code() {
    assert_eq!(WEBVIEW_USER_CLOSED_EXIT_CODE, 3);
    assert!(closed_by_user(Some(3)));
    for other in [Some(0), Some(1), Some(2), None] {
        assert!(!closed_by_user(other), "{other:?}");
    }
    assert_eq!(WindowEnd::ClosedByUser.exit_code(), 3);
    assert_eq!(WindowEnd::Ended.exit_code(), 0);
}

/// One app reopens: the first takes the lock, a second finds it fresh and does not; a lock
/// nobody touched (a killed app) or one that does not read is taken over; only its holder
/// touches or releases it.
#[test]
fn fr_p8_windows_single_instance_lock() {
    let dir = scratch();
    let now = SystemTime::now();
    assert_eq!(try_lock(dir.path(), 100, now).unwrap(), LockOutcome::Acquired);
    assert_eq!(std::fs::read_to_string(dir.path().join(INSTANCE_LOCK_FILE)).unwrap(), "100");
    assert_eq!(try_lock(dir.path(), 100, now).unwrap(), LockOutcome::Acquired, "its own lock");
    assert_eq!(try_lock(dir.path(), 200, now).unwrap(), LockOutcome::HeldBy(100));
    // Touching keeps it; another pid does not take it over by touching.
    touch_lock(dir.path(), 200).unwrap();
    assert_eq!(std::fs::read_to_string(dir.path().join(INSTANCE_LOCK_FILE)).unwrap(), "100");
    // A minute without a touch: the app was killed, and the next one takes it.
    let later = now + Duration::from_secs(60);
    assert_eq!(try_lock(dir.path(), 200, later).unwrap(), LockOutcome::Acquired);
    assert_eq!(std::fs::read_to_string(dir.path().join(INSTANCE_LOCK_FILE)).unwrap(), "200");
    // Only the holder releases it.
    release_lock(dir.path(), 100);
    assert!(dir.path().join(INSTANCE_LOCK_FILE).exists());
    release_lock(dir.path(), 200);
    assert!(!dir.path().join(INSTANCE_LOCK_FILE).exists());
    // A lock that does not read is taken over.
    std::fs::write(dir.path().join(INSTANCE_LOCK_FILE), "garbage").unwrap();
    assert_eq!(try_lock(dir.path(), 300, now).unwrap(), LockOutcome::Acquired);
}

/// The app and its VS Code helpers are separate processes that both rewrite the record, so each
/// read and rewrite holds a cross-process lock on `open-windows.json.lock` (FR-P8 (3)). Two
/// writers, each opening its own file handles, record and forget many times at once, and no
/// change is lost. (`File::lock` locks per open handle, so two threads with their own handles
/// exclude each other as two processes do.)
#[test]
fn fr_p8_windows_concurrent_writers_lose_no_change() {
    const ROUNDS: usize = 150;
    let dir = scratch();
    let path = dir.path().join(OPEN_WINDOWS_FILE);
    let writers: Vec<_> = ["shell", "helper"]
        .into_iter()
        .map(|who| {
            let path = path.clone();
            std::thread::spawn(move || {
                for i in 0..ROUNDS {
                    let e = entry(WindowKind::Vscode, who, &format!("p{i}"), "/f");
                    record_in(&path, e.clone()).unwrap();
                    // Every odd window is closed by the user again.
                    if i % 2 == 1 {
                        forget_in(&path, &e.key()).unwrap();
                    }
                }
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    let mut got: Vec<(String, String)> = load(&path).windows.into_iter().map(|e| (e.computer, e.project)).collect();
    got.sort();
    let mut want: Vec<(String, String)> = ["shell", "helper"]
        .into_iter()
        .flat_map(|who| (0..ROUNDS).filter(|i| i % 2 == 0).map(move |i| (who.to_owned(), format!("p{i}"))))
        .collect();
    want.sort();
    assert_eq!(got, want, "every record and every forget of both writers is kept");
    assert!(dir.path().join(format!("{OPEN_WINDOWS_FILE}.lock")).exists(), "the lock is a sibling file");
}

/// A VS Code window already open is not opened twice: the first launch claims its computer,
/// project and folder before the helper starts, so a second launch (a reopen racing a pick) finds
/// it taken; the claim is given back when the helper fails to start or its window ends.
#[test]
fn fr_p8_windows_a_vscode_window_already_open_is_not_opened_twice() {
    use ember_client::app::ide::{claim_vscode_window, release_vscode_window, vscode_window_open};
    use ember_client::app::open_windows::WindowKey;
    let key = WindowKey { kind: WindowKind::Vscode, computer: "fr-p8-claim".into(), project: "alpha".into(), folder: "/a".into() };
    let other = WindowKey { folder: "/b".into(), ..key.clone() };
    assert!(!vscode_window_open(&key));
    assert!(claim_vscode_window(&key), "the first launch opens it");
    assert!(vscode_window_open(&key));
    assert!(!claim_vscode_window(&key), "a second launch opens no second window");
    assert!(claim_vscode_window(&other), "another folder is another window");
    release_vscode_window(&key);
    assert!(!vscode_window_open(&key));
    assert!(claim_vscode_window(&key), "after it ended it opens again");
    release_vscode_window(&key);
    release_vscode_window(&other);
}

/// SPEC FR-P8 (3): one helper per window, across processes. The lock is per handle, so two
/// holds in one process stand for two helpers.
#[test]
fn fr_p8_windows_a_second_helper_of_a_window_opens_nothing() {
    let dir = scratch();
    let record = dir.path().join("not-made-yet").join(OPEN_WINDOWS_FILE);
    let key = WindowKey {
        kind: WindowKind::Vscode,
        computer: "node-a".into(),
        project: "p".into(),
        folder: "/work/../한글 폴더".into(),
    };
    let first = hold_window_in(&record, &key).unwrap();
    assert!(first.is_some(), "the first helper opens its window");
    assert!(hold_window_in(&record, &key).unwrap().is_none(), "the second opens nothing");
    for other in [
        WindowKey { computer: "node-b".into(), ..key.clone() },
        WindowKey { project: "q".into(), ..key.clone() },
        WindowKey { folder: "/work".into(), ..key.clone() },
        // The fields do not run into each other.
        WindowKey { computer: "node-ap".into(), project: String::new(), ..key.clone() },
    ] {
        assert!(hold_window_in(&record, &other).unwrap().is_some(), "another window opens: {other:?}");
    }
    drop(first);
    assert!(hold_window_in(&record, &key).unwrap().is_some(), "a helper that ended blocks nothing");
    assert!(!record.exists(), "a hold does not change the record");
}
