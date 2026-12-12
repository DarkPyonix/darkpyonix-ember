//! SPEC `FR-X8`: the `ember-server-cli` shim in a process the node started. The command is not
//! installed on the node; a fake server answers the call, so the output and the exit status the
//! process sees are the server's.
#![cfg(unix)]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ember_network::transport::BiStream;
use ember_network::work::{
    self as wire, exec_event, exec_input, input, output, ExecEvent, ExecOutput, ExitStatus, Input, Output, RefusalCode,
    ServerCliAnswer, ServerCliAsk, ServerClis, Work,
};
use ember_node::server_cli::{OpenCall, ServerCliShims, ENV_SOCKET};
use ember_platform::test_support::ScratchSocketDir;
use tokio::io::{duplex, split};

const WORK: [u8; 16] = [8; 16];

fn exec(kind: exec_event::Kind) -> Output {
    Output { kind: Some(output::Kind::Exec(ExecEvent { kind: Some(kind) })) }
}

/// A fake server: for each call, checks the origin, starts, reads stdin to its end and answers with
/// `server:<command> <args>:<stdin>@<project_cwd>` and exit 3; refuses a command named
/// `denied`; for a command named `asks`, asks the terminal first and refuses unless it says yes.
fn fake_server() -> OpenCall {
    Arc::new(|| {
        Box::pin(async {
            let (node, server) = duplex(1 << 16);
            tokio::spawn(async move {
                let (mut from_node, mut to_node) = split(server);
                let work: Work = wire::read_frame(&mut from_node).await.unwrap().unwrap();
                let Some(wire::work::Kind::ServerCli(call)) = work.kind else { panic!("{work:?}") };
                assert_eq!(call.origin, WORK.to_vec());
                if call.command == "denied" {
                    let refusal = wire::refused(RefusalCode::AccessDenied, "Tools access denies denied for this session");
                    wire::write_frame(&mut to_node, &refusal).await.unwrap();
                    return;
                }
                if call.command == "asks" {
                    let ask = Output { kind: Some(output::Kind::ServerCliAsk(ServerCliAsk { prompt: "Run asks on the server?".into() })) };
                    wire::write_frame(&mut to_node, &ask).await.unwrap();
                    let answer: Input = wire::read_frame(&mut from_node).await.unwrap().unwrap();
                    let Some(input::Kind::ServerCliAnswer(ServerCliAnswer { allow })) = answer.kind else { panic!("{answer:?}") };
                    if !allow {
                        let refusal = wire::refused(RefusalCode::AccessDenied, "asks was denied");
                        wire::write_frame(&mut to_node, &refusal).await.unwrap();
                        return;
                    }
                }
                // As the real server does, the process starts (and says so) before its input is read;
                // the shim relays stdin only after Started.
                wire::write_frame(&mut to_node, &exec(exec_event::Kind::Started(1))).await.unwrap();
                let mut stdin = Vec::new();
                while let Some(frame) = wire::read_frame::<_, Input>(&mut from_node).await.unwrap() {
                    match frame.kind {
                        Some(input::Kind::Exec(wire::ExecInput { kind: Some(exec_input::Kind::Stdin(data)) })) => stdin.extend(data),
                        Some(input::Kind::Exec(wire::ExecInput { kind: Some(exec_input::Kind::CloseStdin(_)) })) => break,
                        other => panic!("unexpected input {other:?}"),
                    }
                }
                let text = format!("server:{} {}:{}@{}", call.command, call.args.join(" "), String::from_utf8_lossy(&stdin), call.project_cwd);
                for event in [
                    exec(exec_event::Kind::Stdout(ExecOutput { offset: 0, data: text.into_bytes() })),
                    exec(exec_event::Kind::Exit(ExitStatus { code: Some(3), signal: None })),
                ] {
                    wire::write_frame(&mut to_node, &event).await.unwrap();
                }
            });
            let (r, w) = split(node);
            Ok(BiStream::new(w, r))
        })
    })
}

struct Node {
    _dir: tempfile::TempDir,
    /// The shim directory, short so the work's socket fits `sun_path` under a deep `TMPDIR`.
    _sockets: ScratchSocketDir,
    /// The shims, whose work's socket stays bound while this lives.
    _shims: Arc<ServerCliShims>,
    env: std::collections::BTreeMap<String, String>,
    /// The project folder of the work, with a `src` directory in it.
    project: PathBuf,
}

async fn node(names: &[&str]) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let shim = PathBuf::from(env!("CARGO_BIN_EXE_ember-server-cli"));
    // Each work's socket is bound in `<shims dir>/<32 hex>/`: a short directory in the
    // repository keeps it within `sun_path` under a deep `TMPDIR` (FR-D3a).
    let sockets = ScratchSocketDir::new();
    let shims = ServerCliShims::new(sockets.path().to_path_buf(), shim);
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let project = std::fs::canonicalize(project).unwrap();
    let clis = ServerClis {
        commands: names.iter().map(|n| n.to_string()).collect(),
        project_root: project.to_string_lossy().into_owned(),
    };
    let env = shims.prepare(&WORK, &clis, std::env::var_os("PATH"), fake_server()).unwrap();
    Node { _dir: dir, _sockets: sockets, _shims: shims, env, project }
}

/// Runs `command` in a shell with the node's variables, as a terminal or exec the node started,
/// in `dir` of the project folder.
async fn run(node: &Node, command: &str, stdin: &[u8]) -> std::process::Output {
    run_in(node, "", command, stdin).await
}

async fn run_in(node: &Node, dir: &str, command: &str, stdin: &[u8]) -> std::process::Output {
    let mut child = Command::new("/bin/sh")
        .args(["-c", command])
        .current_dir(node.project.join(dir))
        .envs(&node.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    tokio::time::timeout(Duration::from_secs(20), tokio::task::spawn_blocking(move || child.wait_with_output().unwrap()))
        .await
        .expect("the shim ends with the call")
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_x8_a_registered_name_runs_on_the_server_with_its_input_output_and_status() {
    let node = node(&["ember-x8-tool"]).await;
    let out = run(&node, "ember-x8-tool auth status", b"typed").await;
    assert_eq!(String::from_utf8_lossy(&out.stdout), "server:ember-x8-tool auth status:typed@");
    assert_eq!(out.status.code(), Some(3), "the server process's exit status");
    let out = run_in(&node, "src", "ember-x8-tool pr create", b"").await;
    assert_eq!(String::from_utf8_lossy(&out.stdout), "server:ember-x8-tool pr create:@src", "the directory in the project");
    assert_eq!(out.status.code(), Some(3), "the server process's exit status");
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_x8_a_refused_call_prints_the_reason_and_exits_126() {
    let node = node(&["denied"]).await;
    let out = run(&node, "denied", b"").await;
    assert_eq!(out.status.code(), Some(126));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Tools access denies"), "{out:?}");
    assert!(out.stdout.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_x8_a_name_that_is_not_registered_runs_on_the_node() {
    let node = node(&["ember-x8-tool"]).await;
    let out = run(&node, "printf node-side", b"").await;
    assert_eq!(out.stdout, b"node-side");
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn fr_x8_the_shim_outside_node_work_refuses() {
    let out = Command::new(env!("CARGO_BIN_EXE_ember-server-cli"))
        .env_remove(ENV_SOCKET)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(127));
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_x8_an_ask_with_no_terminal_to_answer_is_a_no() {
    // Pipes, not a terminal: the shim cannot ask the person, so it answers no.
    let node = node(&["asks"]).await;
    let out = run(&node, "asks", b"").await;
    assert_eq!(out.status.code(), Some(126));
    assert!(String::from_utf8_lossy(&out.stderr).contains("asks was denied"), "{out:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_x8_a_call_from_outside_the_project_folder_is_refused() {
    let node = node(&["ember-x8-tool"]).await;
    let out = run(&node, "cd .. && ember-x8-tool status", b"").await;
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("outside"), "{out:?}");
}
