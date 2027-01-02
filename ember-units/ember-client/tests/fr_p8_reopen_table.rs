//! SPEC `FR-P8` (3): the table of `docs/design/REOPEN-WINDOWS.md`. Every kind of window is taken
//! through every state its server and computer can be in when Ember starts. The rounds are the
//! app's own ([`Reopen::round`]); only the server's answer and the clock are the test's.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ember_client::app::ide::editor_of_listing;
use ember_client::app::open_windows::{
    forget_in, late_notice, load, record_in, LaunchError, Reopen, ReopenContext, WindowEntry, WindowKind, OPEN_WINDOWS_FILE, TELL_AFTER,
};
use ember_client::core::api::IdeLaunch;
use ember_client::core::state::{Computer, ConnectionState, Reachability};

const KINDS: [WindowKind; 4] = [WindowKind::Ember, WindowKind::Vscode, WindowKind::Gateway, WindowKind::Web];
const SHELL: ReopenContext = ReopenContext { desktop_shell: true, demo: false };

fn entry(kind: WindowKind) -> WindowEntry {
    WindowEntry {
        kind,
        // The main server serves a web screen: it has no computer.
        computer: if kind == WindowKind::Web { String::new() } else { "node-a".into() },
        project: "alpha".into(),
        folder: "/a".into(),
        session: "s-a".into(),
        opened_at_ms: 1,
    }
}

fn node(reachability: Reachability) -> Vec<Computer> {
    vec![Computer { id: "node-a".into(), name: "node-a".into(), reachability, ..Default::default() }]
}

/// One start: the record of the last run, and what this run does with it second by second.
struct Run {
    _dir: tempfile::TempDir,
    path: PathBuf,
    reopen: Reopen,
    second: u64,
    /// When a window was asked for.
    asked: RefCell<Vec<u64>>,
    opened: Cell<usize>,
    failed: usize,
    late: Vec<(WindowEntry, String)>,
}

impl Run {
    fn start(entries: &[WindowEntry]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(OPEN_WINDOWS_FILE);
        for e in entries {
            record_in(&path, e.clone()).unwrap();
        }
        let reopen = Reopen::new(load(&path).windows);
        Run { _dir: dir, path, reopen, second: 0, asked: RefCell::default(), opened: Cell::new(0), failed: 0, late: Vec::new() }
    }

    /// `seconds` go by with this connection and these computers; `answer` is what opening a window gives.
    async fn pass(
        &mut self,
        seconds: u64,
        connection: &ConnectionState,
        computers: &[Computer],
        answer: impl Fn() -> Result<(), LaunchError>,
    ) {
        for _ in 0..seconds {
            let (second, path) = (self.second, self.path.clone());
            let (asked, opened) = (&self.asked, &self.opened);
            let open = |e: WindowEntry| {
                asked.borrow_mut().push(second);
                let result = answer();
                if result.is_ok() {
                    opened.set(opened.get() + 1);
                    // An open records the window again, as every pick does.
                    record_in(&path, WindowEntry { opened_at_ms: 1000 + second, ..e }).unwrap();
                }
                std::future::ready(result)
            };
            let round = self.reopen.round(Duration::from_secs(second), &self.path, SHELL, connection, computers, open).await;
            self.failed += round.failed.len();
            self.late.extend(round.late);
            self.second += 1;
        }
    }

    fn recorded(&self) -> usize {
        recorded(&self.path)
    }
}

fn recorded(path: &Path) -> usize {
    load(path).windows.len()
}

const CONNECTED: ConnectionState = ConnectionState::Connected;

fn not_yet() -> Result<(), LaunchError> {
    Err(LaunchError::Transient("manager_unreachable".into()))
}

/// After the open the record holds the window, except a Gateway hand-off, which opens once.
fn kept(kind: WindowKind) -> usize {
    usize::from(kind != WindowKind::Gateway)
}

/// Everything is up: each window opens once.
#[tokio::test]
async fn fr_p8_table_server_and_computer_up() {
    for kind in KINDS {
        let mut run = Run::start(&[entry(kind)]);
        run.pass(300, &CONNECTED, &node(Reachability::Online), || Ok(())).await;
        assert_eq!((run.opened.get(), run.recorded()), (1, kept(kind)), "{kind:?}");
        assert!(run.reopen.is_done());
    }
}

/// The server comes up long after this device, as after a power cut: the windows open then.
#[tokio::test]
async fn fr_p8_table_the_server_comes_up_late() {
    for kind in KINDS {
        let mut run = Run::start(&[entry(kind)]);
        let away = ConnectionState::Reconnecting { attempt: 9, retry_in_ms: 1000, error: "refused".into() };
        run.pass(1800, &away, &[], || panic!("nothing is asked for without a server")).await;
        assert!(!run.reopen.is_done(), "{kind:?}: half an hour is not too long");
        run.pass(10, &CONNECTED, &node(Reachability::Online), || Ok(())).await;
        assert_eq!((run.opened.get(), run.recorded()), (1, kept(kind)), "{kind:?}");
    }
}

/// The computer comes up after the server: its windows wait for it. A web screen has no computer.
#[tokio::test]
async fn fr_p8_table_the_computer_comes_up_late() {
    for kind in KINDS {
        let mut run = Run::start(&[entry(kind)]);
        for state in [Reachability::Unknown, Reachability::Offline] {
            run.pass(300, &CONNECTED, &node(state), || Ok(())).await;
        }
        assert_eq!(run.opened.get(), usize::from(kind == WindowKind::Web), "{kind:?}");
        run.pass(10, &CONNECTED, &node(Reachability::Online), || Ok(())).await;
        assert_eq!((run.opened.get(), run.recorded()), (1, kept(kind)), "{kind:?}");
    }
}

/// The computer is up and its editor server is not yet: the window is asked for again, less and
/// less often, stays recorded, and is spoken of once.
#[tokio::test]
async fn fr_p8_table_the_editor_server_comes_up_late() {
    for kind in KINDS {
        let mut run = Run::start(&[entry(kind)]);
        run.pass(TELL_AFTER.as_secs(), &CONNECTED, &node(Reachability::Online), not_yet).await;
        assert!(run.late.is_empty(), "{kind:?}: a slow start is no news");
        run.pass(600, &CONNECTED, &node(Reachability::Online), not_yet).await;
        assert_eq!(run.asked.borrow()[..6], [0, 5, 15, 35, 75, 135], "{kind:?}");
        assert_eq!((run.recorded(), run.failed), (1, 0), "{kind:?}");
        let [(late, reason)] = &run.late[..] else { panic!("{kind:?}: told once, not {:?}", run.late) };
        assert_eq!((late.kind, reason.as_str()), (kind, "manager_unreachable"));
        run.pass(61, &CONNECTED, &node(Reachability::Online), || Ok(())).await;
        assert_eq!((run.opened.get(), run.recorded()), (1, kept(kind)), "{kind:?}");
        assert!(run.reopen.is_done());
    }
}

/// A window the user opened by hand, and maybe closed again, while it waited is theirs: the reopen
/// leaves it alone.
#[tokio::test]
async fn fr_p8_table_a_window_the_user_took_over_is_left_alone() {
    for kind in KINDS {
        for closes in [false, true] {
            let mut run = Run::start(&[entry(kind)]);
            run.pass(8, &CONNECTED, &node(Reachability::Online), not_yet).await;
            record_in(&run.path, WindowEntry { opened_at_ms: 9, ..entry(kind) }).unwrap();
            if closes {
                forget_in(&run.path, &entry(kind).key()).unwrap();
            }
            run.pass(300, &CONNECTED, &node(Reachability::Online), || Ok(())).await;
            assert_eq!((run.opened.get(), run.recorded()), (0, usize::from(!closes)), "{kind:?}, closes: {closes}");
            assert!(run.reopen.is_done());
        }
    }
}

/// What is gone or refused is forgotten and said once. A refused token and a fault of this device
/// keep the window for the next start.
#[tokio::test]
async fn fr_p8_table_what_will_not_open_is_asked_for_once() {
    for kind in KINDS {
        for (error, recorded, failed) in [
            (LaunchError::Gone("x".into()), 0, 1),
            (LaunchError::Refused("x".into()), 0, 1),
            (LaunchError::Local("x".into()), 1, 1),
            (LaunchError::Unauthorized, 1, 0),
        ] {
            let mut run = Run::start(&[entry(kind)]);
            run.pass(300, &CONNECTED, &node(Reachability::Online), || Err(error.clone())).await;
            assert_eq!((run.asked.borrow().len(), run.recorded(), run.failed), (1, recorded, failed), "{kind:?}, {error:?}");
        }
    }
}

/// A computer that is no longer listed takes its windows with it. A web screen has none.
#[tokio::test]
async fn fr_p8_table_the_computer_was_removed() {
    let others = vec![Computer { id: "node-b".into(), name: "node-b".into(), reachability: Reachability::Online, ..Default::default() }];
    for kind in KINDS {
        let mut run = Run::start(&[entry(kind)]);
        run.pass(10, &CONNECTED, &others, || Ok(())).await;
        let web = usize::from(kind == WindowKind::Web);
        assert_eq!((run.opened.get(), run.recorded(), run.failed), (web, web, 1 - web), "{kind:?}");
    }
}

/// One window that waits holds up none of the others.
#[tokio::test]
async fn fr_p8_table_a_waiting_window_holds_up_no_other() {
    let waits = WindowEntry { computer: "node-b".into(), ..entry(WindowKind::Ember) };
    let mut run = Run::start(&[waits, entry(WindowKind::Vscode), entry(WindowKind::Web)]);
    let mut computers = node(Reachability::Online);
    computers.push(Computer { id: "node-b".into(), name: "node-b".into(), reachability: Reachability::Offline, ..Default::default() });
    run.pass(1, &CONNECTED, &computers, || Ok(())).await;
    assert_eq!((run.opened.get(), run.recorded()), (2, 3));
    assert!(!run.reopen.is_done());
}

/// The listing answers 200 also while the computer's editor server does not run. That is no
/// refusal: the window stays and is asked for again.
#[test]
fn fr_p8_table_a_listing_without_an_editor_server_is_not_a_refusal() {
    let listing = |ember: serde_json::Value| -> IdeLaunch {
        serde_json::from_value(serde_json::json!({
            "session": "s-a", "project": "alpha", "folder": "/a",
            "computer": { "name": "node-a", "local": false },
            "targets": [ember],
            "default_ide": "ember",
        }))
        .unwrap()
    };
    let launch = |ose: serde_json::Value| {
        serde_json::json!({ "session": "s-a", "project": "alpha", "computer": "node-a", "folder": "/a", "ose": ose })
    };
    let down = listing(serde_json::json!({
        "kind": "ember", "available": false, "reason": "the manager does not answer", "launch": launch(serde_json::Value::Null),
    }));
    assert_eq!(editor_of_listing(down).err(), Some(LaunchError::Transient("the manager does not answer".into())));
    let up = listing(serde_json::json!({
        "kind": "ember", "available": true,
        "launch": launch(serde_json::json!({
            "endpoint": "", "path": "/ide/ose/", "ticket": "tk", "relay": "/api/computers/node-a/ide/relay/l1",
        })),
    }));
    let opens = editor_of_listing(up).expect("it opens");
    assert_eq!(opens.relay.as_deref(), Some("/api/computers/node-a/ide/relay/l1"));
}

#[test]
fn fr_p8_table_the_notice_says_that_it_goes_on() {
    let late = |kind| (entry(kind), "이유".to_owned());
    assert_eq!(late_notice(&[]), None);
    assert_eq!(
        late_notice(&[late(WindowKind::Ember)]).unwrap(),
        "지난번에 열려 있던 Ember 에디터 창(alpha)을 아직 열지 못했습니다. 계속 다시 시도합니다: 이유"
    );
    assert_eq!(
        late_notice(&[late(WindowKind::Ember), late(WindowKind::Vscode)]).unwrap(),
        "지난번에 열려 있던 창 2개를 아직 열지 못했습니다. 계속 다시 시도합니다: Ember 에디터 (alpha), VS Code (alpha)"
    );
}
