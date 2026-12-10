//! The CLIs registered on the server, wired end to end in the server's own composition: the
//! computers' work clients offer every exec and terminal they start, the node composed into the
//! process makes the shims with the real `ember-server-cli`, and a call comes back to the
//! server's `ServerClis`, which runs the registered binary in the project folder. The terminals
//! are core keepers (`DARKPYONIX_CORE`). Unix only: the shims' socket and the keepers' PTYs.
#![cfg(unix)]

#[path = "compose/mod.rs"]
mod compose;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use ember_network::work::client::{ExecEvents, WorkClient};
use ember_network::work::{self as wire, exec_event, exec_start, term_create, term_event, ExecStart, ExitStatus};
use ember_platform::test_support::{CoreKeepers, ScratchSocketDir};
use ember_server::agents::AgentKind;
use ember_server::api::tools::server_cli::{Approvals, CallOrigins, MountedProjects, ServerClis};
use ember_server::api::tools as tools_api;
use ember_server::computers::{self, Computers, Registry};
use ember_server::events::{AgentEvent, ApprovalDecision};
use ember_server::mcp::McpRegistry;
use ember_server::session::Sessions;
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

/// The registered command; nothing of this name exists on the node.
const TOOL: &str = "ember-wired-tool";
const PROJECT: &str = "wired";
const AGENT: &str = "scripted";

struct Fx {
    store: Arc<Store>,
    sessions: Arc<Sessions>,
    computers: Arc<Computers>,
    origins: Arc<CallOrigins>,
    tools: axum::Router,
    /// The project folder on the node (this machine).
    project: PathBuf,
    /// Written by the registered binary each time the server runs it.
    ran: PathBuf,
    /// A folder of commands only the node has.
    node_bin: PathBuf,
    /// A folder on the node outside the session's folder.
    other: PathBuf,
    session: String,
    _keepers: Option<CoreKeepers>,
    _scratch: ScratchSocketDir,
}

async fn fixture(keepers: Option<CoreKeepers>) -> Fx {
    let scratch = ScratchSocketDir::new();
    let base = scratch.path().canonicalize().unwrap();
    let (project, data, node_bin, other) = (base.join("project"), base.join("data"), base.join("node-bin"), base.join("other"));
    for dir in [&project, &data, &node_bin, &other] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let ran = base.join("ran");
    let server_tool = base.join("server-tool");
    script(&server_tool, &format!("echo \"server ran $* in $(pwd)\"\necho ran >> '{}'\nexit 4\n", ran.display()));
    script(&node_bin.join("ember-node-tool"), "echo \"node ran $*\"\n");

    let store = Arc::new(Store::open_in_memory().unwrap());
    let session = store.create_session(PROJECT, AgentKind::Scripted, &project.display().to_string(), None, "Wired").unwrap().id;
    let sessions = Sessions::new(store.clone(), Vec::new());
    let tools = tools_api::router(store.clone(), McpRegistry::open(store.clone(), &data).unwrap());
    let (status, body) = request(
        &tools,
        Method::POST,
        "/api/tools/clis",
        json!({"id": "wired", "name": "Wired tool", "command": TOOL, "server_path": server_tool.display().to_string()}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let opts = compose::LocalNodeOptions {
        state_dir: Some(base.join("state")),
        socket_dir: Some(base.clone()),
        server_cli_shim: Some(PathBuf::from(env!("CARGO_BIN_EXE_ember-server-cli"))),
    };
    let darkpyonix = keepers.as_ref().map(|k| k.bin().to_path_buf());
    let roots = [project.clone(), other.clone()];
    let computers = compose::composed_with(
        Computers::new(Registry::new(store.clone()), computers::default_connector()),
        opts,
        move |mut config| {
            config.roots.extend(roots.iter().cloned());
            let node = ember_node::api::Node::new(config)?;
            Ok(match &darkpyonix {
                Some(bin) => node.with_darkpyonix_bin(bin.clone()),
                None => node,
            })
        },
    );
    let origins = Arc::new(CallOrigins::default());
    let approvals: Arc<dyn Approvals> = Arc::new(sessions.clone());
    let clis = ServerClis::new(store.clone(), origins.clone(), approvals, Arc::new(MountedProjects::new(&computers)));
    computers.serve_server_clis(Arc::new(clis));
    Fx { store, sessions, computers, origins, tools, project, ran, node_bin, other, session, _keepers: keepers, _scratch: scratch }
}

fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

async fn request(app: &axum::Router, method: Method, uri: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), f).await.expect("timed out")
}

impl Fx {
    /// Set the registered CLI's access: `{scope, id?, mode}` as the Tools API takes it.
    async fn access(&self, change: Value) {
        let (status, body) = request(&self.tools, Method::PUT, "/api/tools/clis/wired/access", change).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// The local computer's work client, as the server hands it out.
    fn work(&self) -> WorkClient {
        self.computers.work(computers::LOCAL).unwrap()
    }

    /// The session's own client, as an agent of the session gets it.
    fn session_work(&self) -> WorkClient {
        self.work().serving(AGENT, self.session.clone())
    }

    fn shell(&self, script: &str) -> ExecStart {
        ExecStart {
            program: Some(exec_start::Program::Shell(script.into())),
            cwd: self.project.display().to_string(),
            ..Default::default()
        }
    }

    fn server_runs(&self) -> usize {
        std::fs::read_to_string(&self.ran).map(|text| text.lines().count()).unwrap_or(0)
    }

    /// A terminal running `/bin/sh` in the project folder, for `session` or else `project`.
    fn terminal(&self, session: Option<&str>, project: Option<&str>) -> wire::TermCreate {
        wire::TermCreate {
            program: Some(term_create::Program::Argv(wire::Argv { args: vec!["/bin/sh".into()] })),
            cwd: self.project.display().to_string(),
            env: HashMap::from([("PS1".to_string(), "$ ".to_string())]),
            size: Some(wire::PtySize { rows: 24, cols: 120 }),
            origin: wire::TermOrigin::User as i32,
            project: project.map(str::to_string),
            session: session.map(str::to_string),
            ..Default::default()
        }
    }
}

async fn run_to_exit(events: &mut ExecEvents) -> (String, ExitStatus) {
    let mut output = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(30), events.recv()).await.unwrap().unwrap();
        match event.expect("an event before the end") {
            exec_event::Kind::Stdout(out) | exec_event::Kind::Stderr(out) => output.extend(out.data),
            exec_event::Kind::Exit(status) => return (String::from_utf8_lossy(&output).into_owned(), status),
            exec_event::Kind::Error(message) => panic!("{message}"),
            exec_event::Kind::Started(_) => {}
        }
    }
}

async fn run(work: &WorkClient, start: ExecStart) -> String {
    let exec = work.exec(start).await.unwrap();
    let (_sender, mut events) = exec.into_split();
    run_to_exit(&mut events).await.0
}

/// A terminal of `work` for `create`, attached; returns its id and the attachment.
async fn open_terminal(work: &WorkClient, create: wire::TermCreate) -> (String, ember_network::work::client::TermAttachment) {
    let made = work.term_create(create).await.unwrap();
    assert!(made.created);
    let id = made.term.unwrap().id;
    let attach = wire::TermAttach {
        id: id.clone(),
        device: "wired-test".into(),
        size: Some(wire::PtySize { rows: 24, cols: 120 }),
        active: true,
        snapshot: Some(true),
        ..Default::default()
    };
    (id, work.term_attach(attach).await.unwrap())
}

/// Reads the terminal until its output so far contains `needle`; returns that output.
async fn read_until(term: &mut ember_network::work::client::TermAttachment, needle: &str) -> String {
    let mut out = String::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(30), term.recv())
            .await
            .unwrap_or_else(|_| panic!("no {needle:?} in {out:?}"))
            .unwrap();
        match event {
            Some(term_event::Kind::Output(o)) => out.push_str(&String::from_utf8_lossy(&o.data)),
            Some(term_event::Kind::Snapshot(s)) => out.push_str(&String::from_utf8_lossy(&s.data)),
            Some(term_event::Kind::Exit(_)) | Some(term_event::Kind::Error(_)) | None => {
                panic!("the terminal ended waiting for {needle:?}: {out:?}")
            }
            Some(_) => {}
        }
        if out.contains(needle) {
            return out;
        }
    }
}

#[tokio::test]
async fn fr_x8_wired_a_node_terminal_runs_the_registered_name_on_the_server() {
    let f = fixture(Some(CoreKeepers::new())).await;
    within(async {
        f.access(json!({"scope": "default", "mode": "allow"})).await;
        let work = f.work();
        let (id, mut term) = open_terminal(&work, f.terminal(Some(f.session.as_str()), None)).await;
        term.sender().input(format!("{TOOL} pr create; echo \"status=$?\"\n").as_bytes()).await.unwrap();
        // The typed line is echoed with `status=$?`; only the run prints `status=4`.
        let out = read_until(&mut term, "status=4").await;
        assert!(out.contains(&format!("server ran pr create in {}", f.project.display())), "{out}");
        assert_eq!(f.server_runs(), 1);
        work.term_kill(&id, None).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn fr_x8_wired_an_agent_exec_runs_the_registered_name_on_the_server() {
    let f = fixture(None).await;
    within(async {
        f.access(json!({"scope": "default", "mode": "allow"})).await;
        let out = run(&f.session_work(), f.shell(&format!("{TOOL} pr create; echo \"status=$?\""))).await;
        assert!(out.contains(&format!("server ran pr create in {}", f.project.display())), "{out}");
        assert!(out.contains("status=4"), "the server's exit status: {out}");
        assert_eq!(f.server_runs(), 1);
    })
    .await;
}

#[tokio::test]
async fn fr_x8_wired_access_deny_at_any_level_starts_nothing() {
    let f = fixture(None).await;
    within(async {
        f.access(json!({"scope": "default", "mode": "allow"})).await;
        for (scope, id) in [("project", PROJECT.to_string()), ("agent", AGENT.to_string()), ("session", f.session.clone())] {
            f.access(json!({"scope": scope, "id": id, "mode": "deny"})).await;
            let out = run(&f.session_work(), f.shell(&format!("{TOOL} pr create; echo \"status=$?\""))).await;
            assert!(!out.contains("server ran"), "denied at the {scope} level: {out}");
            assert!(!out.contains("status=4") && !out.contains("status=0"), "denied at the {scope} level: {out}");
            assert_eq!(f.server_runs(), 0, "denied at the {scope} level, nothing ran");
            f.access(json!({"scope": scope, "id": id, "mode": null})).await;
        }
        // With every level allowing again, it runs.
        let out = run(&f.session_work(), f.shell(TOOL)).await;
        assert!(out.contains("server ran"), "{out}");
    })
    .await;
}

#[tokio::test]
async fn fr_x8_wired_session_ask_waits_for_the_approval() {
    let f = fixture(None).await;
    within(async {
        f.access(json!({"scope": "default", "mode": "ask"})).await;
        let work = f.session_work();
        let start = f.shell(&format!("{TOOL} pr create; echo \"status=$?\""));
        let running = tokio::spawn(async move { run(&work, start).await });
        let approval_id = loop {
            let asked = f.store.events_after(&f.session, 0).unwrap().into_iter().find_map(|e| match e.event {
                AgentEvent::ApprovalRequested { approval_id, needs_person, .. } => {
                    assert!(needs_person, "the person answers a server CLI approval");
                    Some(approval_id)
                }
                _ => None,
            });
            if let Some(id) = asked {
                break id;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(f.server_runs(), 0, "nothing runs before the answer");
        f.sessions.answer(&f.session, &approval_id, ApprovalDecision::AllowOnce).await.unwrap();
        let out = running.await.unwrap();
        assert!(out.contains("server ran pr create"), "{out}");
        assert!(out.contains("status=4"), "{out}");
        assert_eq!(f.server_runs(), 1);
    })
    .await;
}

#[tokio::test]
async fn fr_x8_wired_a_terminal_of_no_session_asks_at_the_terminal() {
    let f = fixture(Some(CoreKeepers::new())).await;
    within(async {
        f.access(json!({"scope": "default", "mode": "ask"})).await;
        let work = f.work();
        // A user's terminal of the project: no session, so the person is asked on it.
        let (id, mut term) = open_terminal(&work, f.terminal(None, Some(PROJECT))).await;
        term.sender().input(format!("{TOOL} pr create; echo \"status=$?\"\n").as_bytes()).await.unwrap();
        read_until(&mut term, "[y/N]").await;
        assert_eq!(f.server_runs(), 0, "nothing runs before the answer");
        term.sender().input(b"y\n").await.unwrap();
        let out = read_until(&mut term, "status=4").await;
        assert!(out.contains("server ran pr create"), "{out}");
        // A no starts nothing.
        term.sender().input(format!("{TOOL} again || echo \"refused-$((1+1))\"\n").as_bytes()).await.unwrap();
        read_until(&mut term, "[y/N]").await;
        term.sender().input(b"n\n").await.unwrap();
        let out = read_until(&mut term, "refused-2").await;
        assert!(!out.contains("server ran again"), "{out}");
        assert_eq!(f.server_runs(), 1);
        work.term_kill(&id, None).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn fr_x8_wired_a_terminal_of_no_session_works_in_its_own_folder() {
    let f = fixture(Some(CoreKeepers::new())).await;
    within(async {
        f.access(json!({"scope": "default", "mode": "allow"})).await;
        let work = f.work();
        // Opened outside the folder of the project's session: its own folder is the project folder.
        let mut create = f.terminal(None, Some(PROJECT));
        create.cwd = f.other.display().to_string();
        let (id, mut term) = open_terminal(&work, create).await;
        term.sender().input(format!("{TOOL} status; echo \"status=$?\"\n").as_bytes()).await.unwrap();
        let out = read_until(&mut term, "status=4").await;
        assert!(out.contains(&format!("server ran status in {}", f.other.display())), "{out}");
        work.term_kill(&id, None).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn fr_x8_wired_an_unregistered_name_runs_on_the_node() {
    let f = fixture(None).await;
    within(async {
        f.access(json!({"scope": "default", "mode": "allow"})).await;
        let mut start = f.shell(&format!("ember-node-tool build; {TOOL} pr create"));
        let path = format!("{}:{}", f.node_bin.display(), std::env::var("PATH").unwrap_or_default());
        start.env.insert("PATH".into(), path);
        let out = run(&f.session_work(), start).await;
        assert!(out.contains("node ran build"), "an unregistered name runs on the node: {out}");
        assert!(out.contains("server ran pr create"), "the registered one on the server: {out}");
        assert_eq!(f.server_runs(), 1);
    })
    .await;
}

#[tokio::test]
async fn fr_x8_wired_work_of_no_project_gets_no_shims() {
    let f = fixture(None).await;
    within(async {
        f.access(json!({"scope": "default", "mode": "allow"})).await;
        let probe = format!("command -v {TOOL} || echo no-shim; echo \"socket=$EMBER_SERVER_CLI_SOCKET.\"");
        // Work that serves no session and no project.
        let exec = f.work().exec(f.shell(&probe)).await.unwrap();
        let work_id = exec.work_id().to_vec();
        assert!(f.origins.get(computers::LOCAL, &work_id).is_none(), "no origin recorded");
        let (_sender, mut events) = exec.into_split();
        let (out, _) = run_to_exit(&mut events).await;
        assert!(out.contains("no-shim") && out.contains("socket=."), "{out}");
        // A session whose folder is not an absolute path has no project folder either.
        let elsewhere = f.store.create_session(PROJECT, AgentKind::Scripted, "relative/folder", None, "Elsewhere").unwrap().id;
        let out = run(&f.work().serving(AGENT, elsewhere), f.shell(&probe)).await;
        assert!(out.contains("no-shim") && out.contains("socket=."), "{out}");
        assert_eq!(f.server_runs(), 0);
    })
    .await;
}

#[tokio::test]
async fn fr_x8_wired_the_origin_is_forgotten_when_the_work_ends() {
    let f = fixture(None).await;
    within(async {
        f.access(json!({"scope": "default", "mode": "allow"})).await;
        let exec = f.session_work().exec(f.shell("read line; echo \"got $line\"")).await.unwrap();
        let work_id = exec.work_id().to_vec();
        let origin = f.origins.get(computers::LOCAL, &work_id).expect("recorded while it runs");
        assert_eq!(origin.session.as_deref(), Some(f.session.as_str()));
        assert_eq!(origin.project_root, f.project);
        let (sender, mut events) = exec.into_split();
        sender.stdin(b"done\n").await.unwrap();
        let (out, _) = run_to_exit(&mut events).await;
        assert!(out.contains("got done"), "{out}");
        assert!(f.origins.get(computers::LOCAL, &work_id).is_none(), "forgotten at its end");
    })
    .await;
}
