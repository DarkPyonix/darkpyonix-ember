//! Sandboxed work on the node (SPEC `FR-X9l`): file work whose context names a sandbox stays in
//! its scope, a sandboxed exec runs under this OS's enforcer or is refused with
//! `SANDBOX_UNAVAILABLE`, and an exec's environment policy builds its environment.
#![cfg(unix)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, Transport};
use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::*;
use ember_network::Network;
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::work as node_work;

/// This test program is its own supervisor, as ember-node is: started as `<this> __sandbox-run
/// ...`, it does that work before the test harness reads the arguments.
#[cfg(target_os = "linux")]
#[used]
#[link_section = ".init_array"]
static SUPERVISOR: extern "C" fn() = {
    extern "C" fn supervise() {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(String::as_str) == Some(ember_platform::sandbox::SUPERVISOR_SUBCOMMAND) {
            std::process::exit(ember_platform::sandbox::supervisor_main(&args[2..]));
        }
    }
    supervise
};

struct Fixture {
    client: WorkClient,
    root: PathBuf,
    /// The node's state directory (its home override), in the repository's `.scratch/`.
    state: PathBuf,
    _transports: (Network, Transport),
    _net: MemNetwork,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn path(&self, rel: &str) -> String {
        self.root.join(rel).display().to_string()
    }
}

async fn start() -> Fixture {
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/node-sandbox-work");
    std::fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(&scratch).unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    let state = dir.path().canonicalize().unwrap().join("state");
    std::fs::create_dir_all(&state).unwrap();
    for d in ["proj/secret", "docs", "other"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    for (file, text) in [("proj/a.txt", "a"), ("proj/.env", "KEY=1"), ("proj/secret/k", "k"), ("docs/d.md", "d"), ("other/o", "o")] {
        std::fs::write(root.join(file), text).unwrap();
    }
    let mut config = NodeConfig::new("test-token", vec![root.clone()]);
    config.state_dir = Some(state.clone());
    let node = Node::new(config).unwrap();
    let net = MemNetwork::new();
    let (node_t, server_t) = (Network::in_memory(&net), net.transport());
    node_t.gate().allow(server_t.peer_id());
    tokio::spawn(node_work::serve(&node_t, node).unwrap());
    let client = WorkClient::new(Dialer::new(server_t.clone()), node_t.peer_id());
    Fixture { client, root, state, _transports: (node_t, server_t), _net: net, _dir: dir }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future).await.expect("timed out")
}

fn entry(path: &str, access: SandboxAccess) -> SandboxPath {
    SandboxPath { target: Some(sandbox_path::Target::Path(path.into())), access: access as i32 }
}

/// Writes `proj`, reads `docs` and the platform defaults, never `proj/secret` nor a `.env` anywhere.
fn project_sandbox(f: &Fixture) -> Sandbox {
    Sandbox {
        read_all: false,
        paths: vec![
            entry(&f.path("proj"), SandboxAccess::Write),
            entry(&f.path("docs"), SandboxAccess::Read),
            entry(&f.path("proj/secret"), SandboxAccess::Deny),
            // The platform defaults, so a confined command finds /bin/sh.
            SandboxPath { target: Some(sandbox_path::Target::Special(SpecialPath::Minimal as i32)), access: SandboxAccess::Read as i32 },
        ],
        network: false,
        deny_read_globs: vec!["**/.env".into()],
    }
}

fn forbidden<T: std::fmt::Debug>(result: Result<T, WorkError>) {
    match result {
        Err(error) => {
            assert_eq!(error.code(), Some(RefusalCode::ForbiddenPath), "{error}");
            assert_eq!(error.errno(), Some("EACCES"), "{error}");
        }
        Ok(value) => panic!("allowed outside the scope: {value:?}"),
    }
}

fn read(path: String) -> FsRead {
    FsRead { path, offset: 0, len: None, hash: false }
}

fn write(path: String) -> FsWrite {
    FsWrite { path, ..Default::default() }
}

#[tokio::test]
async fn fr_x9l_scoped_file_work_reads_and_changes_only_what_the_sandbox_allows() {
    let f = start().await;
    let scoped = f.client.scoped(Some(project_sandbox(&f)));

    // Inside: read and write the project, read the docs.
    within(scoped.fs_read(read(f.path("proj/a.txt")))).await.unwrap();
    within(scoped.fs_write(write(f.path("proj/b.txt")), b"b")).await.unwrap();
    within(scoped.fs_read(read(f.path("docs/d.md")))).await.unwrap();
    within(scoped.fs_mkdir(FsMkdir { path: f.path("proj/new"), ..Default::default() })).await.unwrap();

    // Outside, read-only, denied and denied by glob.
    forbidden(within(scoped.fs_read(read(f.path("other/o")))).await);
    forbidden(within(scoped.fs_stat(f.path("other"))).await);
    forbidden(within(scoped.fs_write(write(f.path("docs/x.md")), b"x")).await);
    forbidden(within(scoped.fs_read(read(f.path("proj/secret/k")))).await);
    forbidden(within(scoped.fs_write(write(f.path("proj/secret/n")), b"n")).await);
    forbidden(within(scoped.fs_read(read(f.path("proj/.env")))).await);
    forbidden(within(scoped.fs_remove(f.path("docs/d.md"), false)).await);
    forbidden(
        within(scoped.fs_rename(FsRename { from: f.path("proj/a.txt"), to: f.path("docs/a.txt"), overwrite: false })).await,
    );
    assert!(f.root.join("docs/d.md").exists() && !f.root.join("docs/x.md").exists() && !f.root.join("docs/a.txt").exists());

    // A listing or glob leaves out what the scope does not let the work read.
    let listing = within(scoped.fs_list(f.path("proj"))).await.unwrap();
    let mut names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["a.txt", "b.txt", "new"]);
    let found = within(scoped.fs_glob(FsGlob { root: f.path("proj"), pattern: "**/*".into(), ..Default::default() }))
        .await
        .unwrap();
    assert!(found.paths.iter().all(|p| !p.contains("secret") && !p.ends_with(".env")), "{:?}", found.paths);

    // The same client with no scope is bound by the node's roots only.
    within(f.client.fs_read(read(f.path("proj/secret/k")))).await.unwrap();
}

#[tokio::test]
async fn fr_x9l_a_scope_with_no_known_access_is_a_bad_request() {
    let f = start().await;
    let bad = Sandbox { paths: vec![entry(&f.path("proj"), SandboxAccess::Unspecified)], ..Default::default() };
    let error = within(f.client.scoped(Some(bad)).fs_stat(f.path("proj"))).await.unwrap_err();
    assert_eq!(error.code(), Some(RefusalCode::BadRequest), "{error}");
}

fn argv(args: &[&str]) -> Option<exec_start::Program> {
    Some(exec_start::Program::Argv(Argv { args: args.iter().map(|a| a.to_string()).collect() }))
}

/// Runs `start` to its exit: (stdout, exit code).
async fn run(client: &WorkClient, start: ExecStart) -> Result<(String, Option<i32>), WorkError> {
    let (_, mut events) = within(client.exec(start)).await?.into_split();
    let mut stdout = Vec::new();
    loop {
        match within(events.recv()).await?.expect("an event before the exit") {
            exec_event::Kind::Stdout(out) => stdout.extend(out.data),
            exec_event::Kind::Exit(status) => return Ok((String::from_utf8_lossy(&stdout).into(), status.code)),
            exec_event::Kind::Error(message) => panic!("exec failed: {message}"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn fr_x9l_a_sandboxed_exec_runs_under_this_os_enforcer_or_is_refused_with_the_reason() {
    let f = start().await;
    let sandbox = project_sandbox(&f);
    let start = ExecStart { program: argv(&["/bin/sh", "-c", "exit 0"]), cwd: f.path("proj"), sandbox: Some(sandbox.clone()), ..Default::default() };

    // What this OS's enforcer says about the same sandbox.
    let platform = ember_platform::sandbox::Sandbox {
        read_all: false,
        paths: vec![
            ember_platform::sandbox::SandboxPath {
                target: ember_platform::sandbox::Target::Path(f.root.join("proj")),
                access: ember_platform::sandbox::Access::Write,
            },
            ember_platform::sandbox::SandboxPath {
                target: ember_platform::sandbox::Target::Path(f.root.join("docs")),
                access: ember_platform::sandbox::Access::Read,
            },
            ember_platform::sandbox::SandboxPath {
                target: ember_platform::sandbox::Target::Path(f.root.join("proj/secret")),
                access: ember_platform::sandbox::Access::Deny,
            },
            ember_platform::sandbox::SandboxPath {
                target: ember_platform::sandbox::Target::Minimal,
                access: ember_platform::sandbox::Access::Read,
            },
        ],
        network: false,
        deny_read_globs: vec!["**/.env".into()],
    };
    let mut command = ember_platform::types::CommandSpec {
        program: ember_platform::types::Program::Argv(vec!["/bin/sh".into(), "-c".into(), "exit 0".into()]),
        cwd: f.root.join("proj"),
        env: Default::default(),
        env_clear: false,
    };
    let context = ember_platform::sandbox::RunContext { terminal: false, state_dir: Some(&f.state) };
    match ember_platform::sandbox::enforcer().wrap_run(&platform, &mut command, &context) {
        Err(unavailable) => {
            let Err(WorkError::Refused { code, message, .. }) = run(&f.client, start).await else {
                panic!("a sandbox this OS cannot enforce ran")
            };
            assert_eq!(code, RefusalCode::SandboxUnavailable);
            assert_eq!(message, unavailable.reason);
        }
        Ok(_) => assert_eq!(run(&f.client, start).await.unwrap().1, Some(0)),
    }
}

#[tokio::test]
async fn fr_x9l_an_env_policy_builds_the_environment_under_the_start_variables() {
    let f = start().await;
    let start = ExecStart {
        program: argv(&["/usr/bin/env"]),
        cwd: f.path("proj"),
        env: HashMap::from([("B".to_string(), "from-start".to_string()), ("A".to_string(), "from-start".to_string())]),
        env_policy: Some(EnvPolicy {
            inherit: EnvInherit::None as i32,
            set: HashMap::from([("A".to_string(), "from-policy".to_string()), ("C".to_string(), "c".to_string())]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (stdout, code) = run(&f.client, start).await.unwrap();
    assert_eq!(code, Some(0));
    let mut lines: Vec<_> = stdout.lines().collect();
    lines.sort();
    assert_eq!(lines, ["A=from-start", "B=from-start", "C=c"]);
}
