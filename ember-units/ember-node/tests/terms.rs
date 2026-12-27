//! Persistent terminal sessions (SPEC §P): the node's terminal work (SPEC FR-X9b) over the
//! in-memory transport, driven through the server's work client. Covers create / attach / detach
//! / re-attach with a snapshot (FR-P1, FR-P2), several clients typing (FR-P3, FR-P4),
//! take/release control, the resize policy, kill, remove, a session outliving every client,
//! finished sessions, idempotent create, and the core keepers behind
//! every session (FR-P9): a new node attaches to them with their screen, a keeper made outside
//! Ember is in the list, and no node secret reaches a terminal.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ember_network::work::client::{TermAttachment, WorkClient};
use ember_network::work::{
    term_create, term_event, term_input, Argv, Empty, ExitStatus, PtySize, RefusalCode, TermAttach, TermCreate, TermInfo,
    TermList, TermOrigin, TermRefusal, TermState,
};
use ember_node::config::NodeConfig;

#[path = "common/term_server.rs"]
mod term_server;
use term_server::{CoreKeepers, TermServer};

const TOKEN: &str = "test-token";

struct Fixture {
    client: WorkClient,
    node: TermServer,
    root: PathBuf,
    state: PathBuf,
    _dir: tempfile::TempDir,
    /// The core keepers of this test (FR-P9); dropped after the node, which kills them.
    keepers: CoreKeepers,
}

fn config(root: &Path, state: &Path) -> NodeConfig {
    NodeConfig { state_dir: Some(state.to_path_buf()), ..NodeConfig::new(TOKEN, vec![root.to_path_buf()]) }
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("root");
    let state = base.join("s");
    std::fs::create_dir_all(&root).unwrap();
    let keepers = CoreKeepers::new();
    let (client, node) = TermServer::start(config(&root, &state), &keepers).await;
    Fixture { client, node, root, state, _dir: dir, keepers }
}

async fn within<T>(fut: impl std::future::Future<Output = T>) -> T {
    // Generous: the suite runs many shells and keepers in parallel, and a slow machine must not
    // turn that into a failure. A hang still ends the test.
    tokio::time::timeout(Duration::from_secs(90), fut).await.expect("timed out")
}

fn size(rows: u32, cols: u32) -> PtySize {
    PtySize { rows, cols }
}

fn req(root: &Path, argv: &[&str]) -> TermCreate {
    let mut env = std::collections::HashMap::new();
    env.insert("PS1".to_string(), "$ ".to_string());
    TermCreate {
        program: Some(term_create::Program::Argv(Argv { args: argv.iter().map(|s| s.to_string()).collect() })),
        cwd: root.display().to_string(),
        env,
        size: Some(size(24, 80)),
        origin: TermOrigin::IdeVscode as i32,
        project: Some(root.display().to_string()),
        ..Default::default()
    }
}

fn hello(id: &str, device: &str, size: Option<PtySize>, active: bool) -> TermAttach {
    TermAttach { id: id.into(), device: device.into(), kind: Some("test".into()), size, active, ..Default::default() }
}

/// The session as of the attach.
fn attached(a: &TermAttachment) -> &TermInfo {
    a.attached().term.as_ref().expect("the attached event names the session")
}

async fn input(a: &TermAttachment, text: impl AsRef<str>) {
    a.sender().input(text.as_ref().as_bytes()).await.unwrap();
}

async fn send(a: &TermAttachment, kind: term_input::Kind) {
    a.sender().send(kind).await.unwrap();
}

/// Append output (and snapshot) bytes to `out` until it contains `needle`; other events are
/// returned in `seen`.
async fn until(a: &mut TermAttachment, out: &mut String, needle: &str, seen: &mut Vec<term_event::Kind>) {
    while !out.contains(needle) {
        match a.recv().await.unwrap() {
            Some(term_event::Kind::Output(output)) => out.push_str(&String::from_utf8_lossy(&output.data)),
            Some(term_event::Kind::Snapshot(snapshot)) => out.push_str(&String::from_utf8_lossy(&snapshot.data)),
            Some(term_event::Kind::Exit(exit)) => {
                panic!("exited ({:?}, {:?}) waiting for {needle:?}; output {out:?}", exit.code, exit.signal)
            }
            Some(ev) => seen.push(ev),
            None => panic!("closed waiting for {needle:?}; output {out:?}"),
        }
    }
}

/// The next event that is not output.
async fn next_control_event(a: &mut TermAttachment) -> term_event::Kind {
    loop {
        match a.recv().await.unwrap() {
            Some(term_event::Kind::Output(_) | term_event::Kind::Clients(_) | term_event::Kind::Snapshot(_)) => continue,
            Some(ev) => return ev,
            None => panic!("closed"),
        }
    }
}

async fn wait_state(c: &WorkClient, id: &str, state: TermState) -> TermInfo {
    loop {
        let t = c.term_get(id).await.unwrap();
        if t.state() == state {
            return t;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn create_attach_detach_and_reattach_with_snapshot() {
    let f = start().await;
    within(async {
        let created = f.client.term_create(req(&f.root, &["/bin/sh"])).await.unwrap();
        assert!(created.created);
        let t = created.term.unwrap();
        assert_eq!(t.state(), TermState::Running);
        assert_eq!(t.origin(), TermOrigin::IdeVscode);
        assert!(t.survives_node_restart, "a keeper holds the terminal");

        let mut a = f.client.term_attach(hello(&t.id, "laptop", Some(size(24, 80)), true)).await.unwrap();
        assert_eq!(attached(&a).clients.len(), 1);
        let (mut out, mut seen) = (String::new(), Vec::new());
        input(&a, "echo hello-$((40+2))\n").await;
        until(&mut a, &mut out, "hello-42", &mut seen).await;
        a.sender().detach().await.unwrap();

        // Nobody attached; still running.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let t2 = f.client.term_get(&t.id).await.unwrap();
        assert_eq!(t2.state(), TermState::Running);
        assert!(t2.clients.is_empty());

        // Re-attach from another device: the snapshot redraws what was there.
        let mut b = f.client.term_attach(hello(&t.id, "phone", None, false)).await.unwrap();
        match b.recv().await.unwrap() {
            Some(term_event::Kind::Snapshot(snapshot)) => {
                let s = String::from_utf8_lossy(&snapshot.data);
                assert!(s.starts_with("\x1bc"), "snapshot starts with a reset");
                assert!(s.contains("hello-42"), "{s:?}");
                assert_eq!(snapshot.size, Some(size(24, 80)));
            }
            other => panic!("expected snapshot first, got {other:?}"),
        }
        let (mut out, mut seen) = (String::new(), Vec::new());
        input(&b, "echo again-$((1+1))\n").await;
        until(&mut b, &mut out, "again-2", &mut seen).await;

        // The plain-text snapshot shows the same screen.
        let snap = f.client.term_snapshot(&t.id).await.unwrap();
        assert!(snap.text.contains("hello-42") && snap.text.contains("again-2"), "{}", snap.text);

        f.client.term_kill(&t.id, None).await.unwrap();
        wait_state(&f.client, &t.id, TermState::Exited).await;
    })
    .await;
}

#[tokio::test]
async fn session_outlives_every_client() {
    let f = start().await;
    within(async {
        let marker = f.root.join("survived");
        let cmd = format!("sleep 1; touch {}; echo done-marker; sleep 30", marker.display());
        let t = f.client.term_create(req(&f.root, &["/bin/sh", "-c", &cmd])).await.unwrap().term.unwrap();
        // Attach and drop without a clean detach (a window that just vanished).
        let a = f.client.term_attach(hello(&t.id, "laptop", None, true)).await.unwrap();
        drop(a);
        tokio::time::sleep(Duration::from_millis(1600)).await;
        assert!(marker.exists(), "the session's process did not outlive its clients");

        let mut b = f.client.term_attach(hello(&t.id, "laptop", None, true)).await.unwrap();
        let (mut out, mut seen) = (String::new(), Vec::new());
        until(&mut b, &mut out, "done-marker", &mut seen).await;
        f.client.term_kill(&t.id, None).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn two_clients_type_and_both_see_everything_in_order() {
    let f = start().await;
    within(async {
        let t = f.client.term_create(req(&f.root, &["cat"])).await.unwrap().term.unwrap();
        let mut a = f.client.term_attach(hello(&t.id, "A", None, true)).await.unwrap();
        let mut b = f.client.term_attach(hello(&t.id, "B", None, false)).await.unwrap();
        let (mut out_a, mut out_b, mut seen) = (String::new(), String::new(), Vec::new());
        for i in 0..4 {
            input(&a, format!("from-a-{i}\n")).await;
            until(&mut b, &mut out_b, &format!("from-a-{i}"), &mut seen).await;
            input(&b, format!("from-b-{i}\n")).await;
            until(&mut a, &mut out_a, &format!("from-b-{i}"), &mut seen).await;
        }
        until(&mut a, &mut out_a, "from-a-3", &mut seen).await;
        until(&mut b, &mut out_b, "from-b-3", &mut seen).await;
        for out in [&out_a, &out_b] {
            let mut at = 0;
            for i in 0..4 {
                for who in ["a", "b"] {
                    let needle = format!("from-{who}-{i}");
                    let pos = out[at..].find(&needle).unwrap_or_else(|| panic!("{needle} missing or out of order in {out:?}"));
                    at += pos + needle.len();
                }
            }
        }
        f.client.term_kill(&t.id, None).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn take_and_release_control() {
    let f = start().await;
    within(async {
        let t = f.client.term_create(req(&f.root, &["cat"])).await.unwrap().term.unwrap();
        let mut a = f.client.term_attach(hello(&t.id, "device-A", None, true)).await.unwrap();
        let mut b = f.client.term_attach(hello(&t.id, "device-B", None, false)).await.unwrap();
        let (a_id, b_id) = (a.client(), b.client());

        send(&a, term_input::Kind::TakeControl(Empty {})).await;
        for x in [&mut a, &mut b] {
            match next_control_event(x).await {
                term_event::Kind::Control(control) if control.controller.is_some() => {
                    let c = control.controller.unwrap();
                    assert_eq!((c.client, c.device.as_str()), (a_id, "device-A"))
                }
                other => panic!("expected control by A, got {other:?}"),
            }
        }
        assert_eq!(f.client.term_get(&t.id).await.unwrap().controller.map(|c| c.client), Some(a_id));

        // B is read-only now: refused, with who controls.
        input(&b, "refused-text\n").await;
        match next_control_event(&mut b).await {
            term_event::Kind::Refused(refused) if refused.reason() == TermRefusal::Controlled => {
                assert_eq!(refused.controller.unwrap().device, "device-A")
            }
            other => panic!("expected refusal, got {other:?}"),
        }
        input(&a, "from-controller\n").await;
        let (mut out, mut seen) = (String::new(), Vec::new());
        until(&mut a, &mut out, "from-controller", &mut seen).await;
        assert!(!out.contains("refused-text"));

        // Release by control work (as a UI would), then B types again.
        f.client.term_control(&t.id, a_id, false).await.unwrap();
        match next_control_event(&mut b).await {
            term_event::Kind::Control(control) if control.controller.is_none() => {}
            other => panic!("expected release, got {other:?}"),
        }
        input(&b, "accepted-again\n").await;
        until(&mut a, &mut out, "accepted-again", &mut seen).await;

        // B takes control, then detaches: control is released for everyone.
        f.client.term_control(&t.id, b_id, true).await.unwrap();
        match next_control_event(&mut a).await {
            term_event::Kind::Control(control) if control.controller.is_some() => assert_eq!(control.controller.unwrap().client, b_id),
            other => panic!("expected control by B, got {other:?}"),
        }
        b.sender().detach().await.unwrap();
        match next_control_event(&mut a).await {
            term_event::Kind::Control(control) if control.controller.is_none() => {}
            other => panic!("expected release on detach, got {other:?}"),
        }
        assert!(f.client.term_get(&t.id).await.unwrap().controller.is_none());
        f.client.term_kill(&t.id, None).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn size_follows_controller_else_most_recently_active_client() {
    let f = start().await;
    within(async {
        let small = size(30, 100);
        let big = size(40, 120);
        let t = f.client.term_create(req(&f.root, &["/bin/sh"])).await.unwrap().term.unwrap();
        assert_eq!(t.size, Some(size(24, 80)));

        // An active attach takes the PTY to its size before the snapshot.
        let mut a = f.client.term_attach(hello(&t.id, "A", Some(small), true)).await.unwrap();
        assert_eq!(attached(&a).size, Some(small));
        let (mut out, mut seen) = (String::new(), Vec::new());
        input(&a, "stty size\n").await;
        until(&mut a, &mut out, "30 100", &mut seen).await;

        // A passive attach (restoring a terminal list) does not.
        let mut b = f.client.term_attach(hello(&t.id, "B", Some(big), false)).await.unwrap();
        assert_eq!(attached(&b).size, Some(small));
        // B types: it is now the most recently active client.
        input(&b, "stty size\n").await;
        let mut out_b = String::new();
        until(&mut b, &mut out_b, "40 120", &mut seen).await;
        assert_eq!(f.client.term_get(&t.id).await.unwrap().size, Some(big));

        // A takes control: the size follows the controller, also when it resizes.
        send(&a, term_input::Kind::TakeControl(Empty {})).await;
        loop {
            if f.client.term_get(&t.id).await.unwrap().size == Some(small) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let narrow = size(20, 70);
        send(&a, term_input::Kind::Resize(narrow)).await;
        out.clear();
        input(&a, "stty size\n").await;
        until(&mut a, &mut out, "20 70", &mut seen).await;
        // B's own resize does not move the PTY while A controls it.
        send(&b, term_input::Kind::Resize(big)).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(f.client.term_get(&t.id).await.unwrap().size, Some(narrow));
        f.client.term_kill(&t.id, None).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn kill_ends_the_session_and_finished_sessions_replay_their_output() {
    let f = start().await;
    within(async {
        let t = f.client.term_create(req(&f.root, &["sleep", "30"])).await.unwrap().term.unwrap();
        let mut a = f.client.term_attach(hello(&t.id, "A", None, true)).await.unwrap();
        f.client.term_kill(&t.id, None).await.unwrap();
        loop {
            match a.recv().await.unwrap() {
                Some(term_event::Kind::Exit(exit)) => {
                    assert_eq!((exit.code, exit.signal), (None, Some(1)), "SIGHUP first");
                    break;
                }
                Some(_) => continue,
                None => panic!("closed without exit"),
            }
        }
        assert_eq!(a.recv().await.unwrap(), None, "exit is the last event");
        let done = f.client.term_get(&t.id).await.unwrap();
        assert_eq!(done.state(), TermState::Exited);
        assert!(done.finished_ms.is_some() && done.pid.is_none());

        // A task that finished while nobody watched: attach shows its output, then its exit.
        let t = f.client.term_create(req(&f.root, &["/bin/sh", "-c", "echo built-ok; exit 3"])).await.unwrap().term.unwrap();
        wait_state(&f.client, &t.id, TermState::Exited).await;
        let mut b = f.client.term_attach(hello(&t.id, "B", None, true)).await.unwrap();
        match b.recv().await.unwrap() {
            Some(term_event::Kind::Snapshot(snapshot)) => assert!(String::from_utf8_lossy(&snapshot.data).contains("built-ok")),
            other => panic!("expected snapshot, got {other:?}"),
        }
        assert_eq!(b.recv().await.unwrap(), Some(term_event::Kind::Exit(ExitStatus { code: Some(3), signal: None })));

        // Finished sessions can be forgotten; running ones cannot.
        let running = f.client.term_create(req(&f.root, &["sleep", "30"])).await.unwrap().term.unwrap();
        let e = f.client.term_remove(&running.id).await.unwrap_err();
        assert_eq!(e.code(), Some(RefusalCode::Conflict), "{e:?}");
        f.client.term_remove(&t.id).await.unwrap();
        assert_eq!(f.client.term_get(&t.id).await.unwrap_err().code(), Some(RefusalCode::NotFound));
        assert_eq!(f.client.term_remove(&t.id).await.unwrap_err().code(), Some(RefusalCode::NotFound));
        f.client.term_kill(&running.id, Some(9)).await.unwrap();
        let k = wait_state(&f.client, &running.id, TermState::Exited).await;
        assert_eq!(k.exit.and_then(|exit| exit.signal), Some(9));
    })
    .await;
}

#[tokio::test]
async fn key_makes_create_idempotent_and_listing_filters() {
    let f = start().await;
    within(async {
        let mut r = req(&f.root, &["sleep", "30"]);
        r.key = Some("vscode:term-1".into());
        r.tags.insert("vscode.pid".into(), "1234".into());
        let first = f.client.term_create(r.clone()).await.unwrap();
        let second = f.client.term_create(r).await.unwrap();
        assert!(first.created && !second.created);
        let (first, second) = (first.term.unwrap(), second.term.unwrap());
        assert_eq!(first.id, second.id);
        assert_eq!(second.tags.get("vscode.pid").map(String::as_str), Some("1234"));

        let mut other = req(&f.root, &["sleep", "30"]);
        other.origin = TermOrigin::Agent as i32;
        other.project = Some("/elsewhere".into());
        let o = f.client.term_create(other).await.unwrap().term.unwrap();

        let project = f.root.display().to_string();
        let mine = f.client.term_list(TermList { project: Some(project), ..Default::default() }).await.unwrap();
        assert_eq!(mine.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec![first.id.as_str()]);
        let agents = f.client.term_list(TermList { origin: Some(TermOrigin::Agent as i32), ..Default::default() }).await.unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].id, o.id);

        // Outside the roots: refused like exec.
        let mut bad = req(&f.root, &["true"]);
        bad.cwd = "/".into();
        assert_eq!(f.client.term_create(bad).await.unwrap_err().code(), Some(RefusalCode::ForbiddenPath));

        for id in [first.id, o.id] {
            f.client.term_kill(&id, None).await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn fr_p9_a_new_node_attaches_to_running_keepers_with_their_screen() {
    let f = start().await;
    within(async {
        let t = f.client.term_create(req(&f.root, &["/bin/sh"])).await.unwrap().term.unwrap();
        let mut a = f.client.term_attach(hello(&t.id, "A", None, true)).await.unwrap();
        let (mut out, mut seen) = (String::new(), Vec::new());
        input(&a, "X=42; echo before-$X\n").await;
        until(&mut a, &mut out, "before-42", &mut seen).await;
        drop(a);

        // "Restart": a second node with the same keepers. (The first one still runs in this
        // process; only the second is used from here on.)
        let (c2, _node2) = TermServer::start(config(&f.root, &f.state), &f.keepers).await;
        let t2 = c2.term_get(&t.id).await.unwrap();
        assert_eq!(t2.state(), TermState::Running);
        assert!(t2.adopted);
        assert_eq!(t2.origin(), TermOrigin::IdeVscode, "the origin comes back from the keeper's tags");

        // The keeper replayed its output, so the new model has the screen from before.
        let snap = c2.term_snapshot(&t.id).await.unwrap();
        assert!(String::from_utf8_lossy(&snap.data).contains("before-42"));

        // Input through the new node reaches the same shell (its variable is still set).
        let b = c2.term_attach(hello(&t.id, "B", None, true)).await.unwrap();
        let file = f.root.join("adopted.txt");
        input(&b, format!("echo $X-adopted > {}\n", file.display())).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            if std::fs::read_to_string(&file).map(|s| s.trim() == "42-adopted").unwrap_or(false) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the adopted shell never wrote {}", file.display());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        c2.term_kill(&t.id, Some(9)).await.unwrap();
        wait_state(&c2, &t.id, TermState::Exited).await;
    })
    .await;
}

/// SPEC FR-P8 (2), #1259: a machine that goes down kills every node, keeper and shell. After the
/// core's `term restore` (its manager runs it at start), a new node lists the user's shell under
/// its old id with its folder, title and session, and it takes input there. A terminal with a
/// program of its own is not run again.
#[cfg(unix)]
#[tokio::test]
async fn fr_p8_a_shell_comes_back_under_its_id_after_everything_was_killed_and_a_command_does_not() {
    let f = start().await;
    within(async {
        let folder = f.root.join("work");
        std::fs::create_dir_all(&folder).unwrap();
        let shell = TermCreate {
            program: None,
            cwd: folder.display().to_string(),
            title: Some("build".into()),
            session: Some("s-1".into()),
            ..req(&f.root, &[])
        };
        let shell = f.client.term_create(shell).await.unwrap().term.unwrap();
        let command = f.client.term_create(req(&f.root, &["/bin/sh"])).await.unwrap().term.unwrap();

        // The machine goes down: the shells and their keepers, by SIGKILL.
        let listed: Vec<serde_json::Value> = serde_json::from_str(f.keepers.list_json().trim()).unwrap();
        assert_eq!(listed.len(), 2, "{listed:?}");
        for k in &listed {
            let pid = |name: &str| k[name].as_i64().unwrap() as libc::pid_t;
            // SAFETY: kill(2) on processes this test started.
            unsafe {
                libc::killpg(pid("child_pid"), libc::SIGKILL);
                libc::kill(pid("pid"), libc::SIGKILL);
            }
        }
        while !f.keepers.ids().is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // It is up again: the core restores, then a new node starts.
        f.keepers.term(&["restore"]);
        let (client, _node) = TermServer::start(config(&f.root, &f.state), &f.keepers).await;
        let all = client.term_list(TermList::default()).await.unwrap();
        assert_eq!(all.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), [shell.id.as_str()], "not {}", command.id);
        let back = &all[0];
        assert_eq!(back.state(), TermState::Running);
        assert_eq!(back.cwd, shell.cwd);
        assert_eq!((back.title.as_str(), back.session.as_deref()), ("build", Some("s-1")));
        assert_eq!(back.origin(), TermOrigin::IdeVscode);

        let mut a = client.term_attach(hello(&back.id, "A", None, true)).await.unwrap();
        let (mut out, mut seen) = (String::new(), Vec::new());
        until(&mut a, &mut out, "재시작 후 복원됨", &mut seen).await;
        input(&a, "pwd > here.txt; echo done-$((3+4))\n").await;
        until(&mut a, &mut out, "done-7", &mut seen).await;
        let here = std::fs::read_to_string(folder.join("here.txt")).unwrap();
        assert_eq!(Path::new(here.trim()).canonicalize().unwrap(), folder.canonicalize().unwrap());
        client.term_kill(&back.id, Some(9)).await.unwrap();
        wait_state(&client, &back.id, TermState::Exited).await;
    })
    .await;
}

#[tokio::test]
async fn fr_p9_sessions_are_keepers_with_the_nodes_tags() {
    let f = start().await;
    within(async {
        let mut r = req(&f.root, &["/bin/sh"]);
        r.key = Some("k-1".into());
        r.title = Some("build".into());
        r.session = Some("s-1".into());
        r.tags.insert("vscode.mode".into(), "task".into());
        let t = f.client.term_create(r).await.unwrap().term.unwrap();
        let listed: Vec<serde_json::Value> = serde_json::from_str(f.keepers.list_json().trim()).unwrap();
        let k = listed.iter().find(|k| k["term_id"] == t.id.as_str()).expect("the session is a keeper");
        let tags = &k["tags"];
        assert_eq!(tags["ember.origin"], "ide-vscode");
        assert_eq!(tags["ember.key"], "k-1");
        assert_eq!(tags["ember.title"], "build");
        assert_eq!(tags["ember.session"], "s-1");
        assert_eq!(tags["ember.tag.vscode.mode"], "task");
        f.client.term_kill(&t.id, Some(9)).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn fr_p9_no_node_secret_reaches_a_terminal() {
    let f = start().await;
    within(async {
        let mut r = req(&f.root, &["/bin/sh", "-c", "echo tok=${MY_SECRET_TOKEN:-none} ok=${PLAIN:-none}; exec /bin/sh"]);
        r.env.insert("MY_SECRET_TOKEN".into(), "do-not-pass".into());
        r.env.insert("PLAIN".into(), "yes".into());
        let t = f.client.term_create(r).await.unwrap().term.unwrap();
        let mut a = f.client.term_attach(hello(&t.id, "A", None, true)).await.unwrap();
        let (mut out, mut seen) = (String::new(), Vec::new());
        until(&mut a, &mut out, "ok=yes", &mut seen).await;
        assert!(out.contains("tok=none"), "{out}");
        f.client.term_kill(&t.id, Some(9)).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn fr_p9_a_keeper_made_outside_ember_is_in_the_nodes_list() {
    let f = start().await;
    within(async {
        // As VS Code's profile or a person would: straight through the core CLI.
        let made: serde_json::Value = serde_json::from_str(
            f.keepers.term(&["new", "--cwd", &f.root.display().to_string(), "--", "/bin/sh"]).trim(),
        )
        .unwrap();
        let id = made["term_id"].as_str().unwrap().to_string();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let t = loop {
            let all = f.client.term_list(TermList::default()).await.unwrap();
            if let Some(t) = all.into_iter().find(|t| t.id == id) {
                break t;
            }
            assert!(std::time::Instant::now() < deadline, "the node never listed keeper {id}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        assert_eq!(t.state(), TermState::Running);
        assert_eq!(t.origin(), TermOrigin::User, "no ember.origin tag: made by hand");
        let mut a = f.client.term_attach(hello(&id, "A", None, true)).await.unwrap();
        let (mut out, mut seen) = (String::new(), Vec::new());
        input(&a, "echo outside-$((3+4))\n").await;
        until(&mut a, &mut out, "outside-7", &mut seen).await;
        f.client.term_kill(&id, None).await.unwrap();
        wait_state(&f.client, &id, TermState::Exited).await;
    })
    .await;
}

/// FR-P9, #1238: a keeper the VS Code extension made (its New command tags `vscode.profile=1`, a
/// task `vscode.mode=task`) carries no `ember.origin`, and the node lists it as `ide-vscode`, so the
/// client's list shows the origin IDE (FR-P6).
#[tokio::test]
async fn fr_p9_a_vscode_keeper_is_listed_as_ide_vscode() {
    let f = start().await;
    within(async {
        let root = f.root.display().to_string();
        let mut ids = Vec::new();
        for tag in ["vscode.profile=1", "vscode.mode=task"] {
            let made: serde_json::Value = serde_json::from_str(
                f.keepers.term(&["new", "--cwd", &root, "--project", &root, "--tag", tag, "--", "/bin/sh"]).trim(),
            )
            .unwrap();
            ids.push(made["term_id"].as_str().unwrap().to_string());
        }
        for id in &ids {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            let t = loop {
                let all = f.client.term_list(TermList::default()).await.unwrap();
                if let Some(t) = all.into_iter().find(|t| &t.id == id) {
                    break t;
                }
                assert!(std::time::Instant::now() < deadline, "the node never listed keeper {id}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            };
            assert_eq!(t.origin(), TermOrigin::IdeVscode, "keeper {id} has a vscode.* tag");
            f.client.term_kill(id, None).await.unwrap();
            wait_state(&f.client, id, TermState::Exited).await;
        }
    })
    .await;
}

/// FR-L18.10 (1)-(3): a create records the Ember session it serves; the node reports it and
/// lists only that session's terminals for `TermList.session`.
#[tokio::test]
async fn fr_l18_10_a_terminal_records_its_session_lists_and_filters_by_it() {
    let f = start().await;
    within(async {
        let mut a = req(&f.root, &["sleep", "30"]);
        a.origin = TermOrigin::Agent as i32;
        a.session = Some("s-alice".into());
        let mut b = req(&f.root, &["sleep", "30"]);
        b.origin = TermOrigin::Agent as i32;
        b.session = Some("s-bob".into());
        let none = req(&f.root, &["sleep", "30"]);
        let a = f.client.term_create(a).await.unwrap().term.unwrap();
        let b = f.client.term_create(b).await.unwrap().term.unwrap();
        let none = f.client.term_create(none).await.unwrap().term.unwrap();
        assert_eq!(a.session.as_deref(), Some("s-alice"), "the create answer reports the session");
        assert_eq!(f.client.term_get(&b.id).await.unwrap().session.as_deref(), Some("s-bob"));
        assert_eq!(none.session, None, "a creator that names no session leaves it out");

        let alice = f.client.term_list(TermList { session: Some("s-alice".into()), ..Default::default() }).await.unwrap();
        assert_eq!(alice.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec![a.id.as_str()]);
        let bob = f
            .client
            .term_list(TermList { session: Some("s-bob".into()), origin: Some(TermOrigin::Agent as i32), running: Some(true), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(bob.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec![b.id.as_str()]);
        let nobody = f.client.term_list(TermList { session: Some("s-carol".into()), ..Default::default() }).await.unwrap();
        assert!(nobody.is_empty(), "{nobody:?}");
        let all = f.client.term_list(TermList::default()).await.unwrap();
        assert_eq!(all.len(), 3, "no session filter lists every terminal");

        for id in [a.id, b.id, none.id] {
            f.client.term_kill(&id, Some(9)).await.unwrap();
        }
    })
    .await;
}

/// FR-L18.10 (1): the session id lives in the keeper, so a node started again reports it and
/// filters by it.
#[tokio::test]
async fn fr_l18_10_the_session_survives_a_node_restart() {
    let f = start().await;
    within(async {
        let mut r = req(&f.root, &["/bin/sh"]);
        r.origin = TermOrigin::Agent as i32;
        r.session = Some("s-alice".into());
        let t = f.client.term_create(r).await.unwrap().term.unwrap();

        let (c2, _node2) = TermServer::start(config(&f.root, &f.state), &f.keepers).await;
        let t2 = c2.term_get(&t.id).await.unwrap();
        assert!(t2.adopted);
        assert_eq!(t2.session.as_deref(), Some("s-alice"), "the session comes back from the keeper's tags");
        let listed = c2.term_list(TermList { session: Some("s-alice".into()), ..Default::default() }).await.unwrap();
        assert_eq!(listed.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), vec![t.id.as_str()]);

        c2.term_kill(&t.id, Some(9)).await.unwrap();
        wait_state(&c2, &t.id, TermState::Exited).await;
    })
    .await;
}

/// #474: a node with a running-session cap refuses one more create with `Conflict`; a keyed
/// create of a running session still answers it, and killing one frees a slot.
#[cfg(unix)]
#[tokio::test]
async fn fr_p1_terms_running_session_cap_refuses_one_more() {
    within(async {
        let f = start().await;
        f.node.terms().set_max_running(2);
        let mut keyed = req(&f.root, &["/bin/sh"]);
        keyed.key = Some("k".into());
        let a = f.client.term_create(keyed.clone()).await.unwrap().term.unwrap();
        let _b = f.client.term_create(req(&f.root, &["/bin/sh"])).await.unwrap();
        let e = f.client.term_create(req(&f.root, &["/bin/sh"])).await.map(drop).unwrap_err();
        assert_eq!(e.code(), Some(RefusalCode::Conflict), "{e:?}");
        let again = f.client.term_create(keyed).await.unwrap();
        assert!(!again.created && again.term.unwrap().id == a.id);
        f.client.term_kill(&a.id, None).await.unwrap();
        let mut freed = false;
        for _ in 0..100 {
            if f.client.term_create(req(&f.root, &["/bin/sh"])).await.is_ok() {
                freed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(freed, "a killed session frees its slot");
    })
    .await;
}

/// A finished session the node forgets has its keeper ended too: a keeper left running is found
/// again by the next listing, and the attach restarts the idle time after which it ends.
#[tokio::test]
async fn fr_p9_forgotten_finished_sessions_leave_no_keeper() {
    within(async {
        let f = start().await;
        only_the_newest_finished_keeper_stays(&f.client, &f.node, &f.root, &f.keepers).await;
    })
    .await;
}

/// The node ends a keeper at the address it attached to, so a keeper that `darkpyonix term rm`
/// does not find (it looks by multicast, and a slow keeper answers too late) ends all the same.
#[cfg(unix)]
#[tokio::test]
async fn fr_p9_a_keeper_term_rm_does_not_find_is_ended() {
    use std::os::unix::fs::PermissionsExt;
    within(async {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (root, state, bin) = (base.join("root"), base.join("s"), base.join("darkpyonix"));
        std::fs::create_dir_all(&root).unwrap();
        let keepers = CoreKeepers::new();
        let script = format!(
            "#!/bin/sh\nif [ \"$1 $2\" = 'term rm' ]; then echo \"no terminal $3 answers discovery\" >&2; exit 1; fi\nexec '{}' \"$@\"\n",
            keepers.bin().display()
        );
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (client, node) = TermServer::start_with(config(&root, &state), &bin).await;
        only_the_newest_finished_keeper_stays(&client, &node, &root, &keepers).await;

        let id = client.term_list(TermList::default()).await.unwrap().remove(0).id;
        client.term_remove(&id).await.unwrap();
        assert!(!keepers.ids().contains(&id), "removing a finished session returns once its keeper has gone");
    })
    .await;
}

/// With room for one finished session, three that finish leave the newest and its keeper only.
async fn only_the_newest_finished_keeper_stays(client: &WorkClient, node: &TermServer, root: &Path, keepers: &CoreKeepers) {
    node.terms().set_max_finished(1);
    let mut made = Vec::new();
    for _ in 0..3 {
        let id = client.term_create(req(root, &["/bin/sh", "-c", "exit 0"])).await.unwrap().term.unwrap().id;
        wait_state(client, &id, TermState::Exited).await;
        made.push(id);
    }
    let last = made[2].clone();
    let end = std::time::Instant::now() + Duration::from_secs(45);
    loop {
        let left = keepers.ids();
        if left == [last.clone()] {
            break;
        }
        assert!(std::time::Instant::now() < end, "made {made:?}, but these keepers still run: {left:?}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let kept = client.term_get(&last).await.unwrap();
    assert_eq!((kept.state(), kept.id), (TermState::Exited, last), "the newest finished session stays");
}
