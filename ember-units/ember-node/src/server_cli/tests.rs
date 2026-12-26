//! SPEC `FR-X8`, the node's side: shims per work, and the relay of a call to the server. The
//! shim and the server are fakes speaking the work frames over in-memory streams.

use std::time::Duration;

use ember_network::work::{exec_event, output, ExecEvent, ExecOutput, ExitStatus, Output, ServerCliCall};
use ember_platform::test_support::ScratchSocketDir;
use tokio::io::{duplex, split, DuplexStream};

use super::*;

const WORK: [u8; 16] = [7; 16];

/// An opener that hands the server's end of each call stream to the receiver it returns: the
/// connection one work came in on.
fn opener() -> (OpenCall, tokio::sync::mpsc::Receiver<DuplexStream>) {
    let (calls, server) = tokio::sync::mpsc::channel(4);
    let open: OpenCall = Arc::new(move || {
        let calls = calls.clone();
        Box::pin(async move {
            let (node, server) = duplex(1 << 16);
            calls.send(server).await.map_err(io::Error::other)?;
            let (r, w) = split(node);
            Ok(BiStream::new(w, r))
        })
    });
    (open, server)
}

/// Shims under `root`, and an opener for the work they prepare whose streams reach `server`.
/// `root` is a [`ScratchSocketDir`] and holds the sockets too (FR-D3a).
fn shims(root: &Path) -> (Arc<ServerCliShims>, OpenCall, tokio::sync::mpsc::Receiver<DuplexStream>) {
    let (open, server) = opener();
    let shims = ServerCliShims::new(root.to_path_buf(), Some(root.to_path_buf()), PathBuf::from("/bin/echo"));
    (shims, open, server)
}

/// What a socket of `work_id` stands for, with calls opened by `open`.
fn origin(work_id: &[u8], open: OpenCall) -> Origin {
    Origin { work_id: work_id.to_vec(), project_root: PathBuf::from(ROOT), open }
}

const ROOT: &str = "/home/me/app";

fn clis(names: &[&str]) -> wire::ServerClis {
    wire::ServerClis { commands: names.iter().map(|n| n.to_string()).collect(), project_root: ROOT.into() }
}

fn call() -> ServerCliCall {
    call_from(&format!("{ROOT}/src/lib"))
}

fn call_from(node_cwd: &str) -> ServerCliCall {
    ServerCliCall {
        command: "gh".into(),
        args: vec!["auth".into()],
        pty: None,
        origin: vec![1; 16],
        node_cwd: node_cwd.into(),
        project_cwd: "../../made-up".into(),
    }
}

#[tokio::test]
async fn fr_x8_prepare_puts_one_shim_per_registered_name_in_front_of_path() {
    let dir = ScratchSocketDir::new();
    let (shims, open, _server) = shims(dir.path());
    let env = shims.prepare(&WORK, &clis(&["gh", "gcloud", "../evil"]), Some(OsString::from("/usr/bin:/bin")), open.clone()).unwrap();
    let shim_dir = dir.path().join(hex::encode(WORK));
    assert_eq!(env["PATH"], format!("{}:/usr/bin:/bin", shim_dir.display()));
    assert!(Path::new(&env[ENV_SOCKET]).exists(), "the work's own socket");
    assert!(!env.keys().any(|name| name.contains("TOKEN")), "no token variable: {env:?}");
    for name in ["gh", "gcloud"] {
        assert_eq!(std::fs::read_link(shim_dir.join(name)).unwrap(), PathBuf::from("/bin/echo"));
    }
    assert_eq!(std::fs::read_dir(&shim_dir).unwrap().count(), 2, "two shims; an invalid name gets no shim");
    assert!(shims.is_prepared(&WORK));

    shims.release(&WORK);
    assert!(!shim_dir.exists(), "released work leaves no shims");
    assert!(!shims.is_prepared(&WORK));
    assert!(shims.prepare(&WORK, &clis(&[]), None, open.clone()).unwrap().is_empty(), "no names, no variables");
    let relative = wire::ServerClis { commands: vec!["gh".into()], project_root: "app".into() };
    assert!(shims.prepare(&WORK, &relative, None, open).unwrap().is_empty(), "no absolute project root, no shims");
}

#[tokio::test]
async fn fr_x8_a_call_reaches_the_server_with_its_sockets_origin_and_relays_back() {
    let (open, mut server) = opener();
    let origin = origin(&WORK, open);
    let (shim, node_end) = duplex(1 << 16);
    let (node_in, node_out) = split(node_end);
    let relay = tokio::spawn(async move { origin.relay_call(node_in, node_out).await });
    let (mut shim_in, mut shim_out) = split(shim);
    shim_hello(&mut shim_out, call()).await.unwrap();
    let stdin = Input { kind: Some(input::Kind::Exec(wire::ExecInput { kind: Some(wire::exec_input::Kind::Stdin(b"y".to_vec())) })) };
    wire::write_frame(&mut shim_out, &stdin).await.unwrap();

    let (mut server_in, mut server_out) = split(tokio::time::timeout(Duration::from_secs(5), server.recv()).await.unwrap().unwrap());
    let work: Work = wire::read_frame(&mut server_in).await.unwrap().unwrap();
    let Some(wire::work::Kind::ServerCli(got)) = work.kind else { panic!("{work:?}") };
    assert_eq!(got.origin, WORK.to_vec(), "the origin is the socket's work, not what the shim said");
    assert_eq!(got.project_cwd, "src/lib", "the directory relative to the project root, set by the node");
    assert_eq!((got.command.as_str(), got.args.as_slice()), ("gh", &["auth".to_string()][..]));
    assert_eq!(work.encoding, Encoding::None as i32);
    assert_eq!(work.context.unwrap().work_id.len(), 16);
    let relayed: Input = wire::read_frame(&mut server_in).await.unwrap().unwrap();
    assert_eq!(relayed, stdin);

    let exec = |kind| Output { kind: Some(output::Kind::Exec(ExecEvent { kind: Some(kind) })) };
    let events = [
        exec(exec_event::Kind::Stdout(ExecOutput { offset: 0, data: b"server account".to_vec() })),
        exec(exec_event::Kind::Exit(ExitStatus { code: Some(0), signal: None })),
    ];
    for event in &events {
        wire::write_frame(&mut server_out, event).await.unwrap();
    }
    drop((server_in, server_out));
    for event in events {
        let got: Output = wire::read_frame(&mut shim_in).await.unwrap().unwrap();
        assert_eq!(got, event);
    }
    tokio::time::timeout(Duration::from_secs(5), relay).await.unwrap().unwrap();
}

#[tokio::test]
async fn fr_x8_a_shim_that_goes_away_cancels_the_call() {
    let (open, mut server) = opener();
    let origin = origin(&WORK, open);
    let (shim, node_end) = duplex(1 << 16);
    let (node_in, node_out) = split(node_end);
    let relay = tokio::spawn(async move { origin.relay_call(node_in, node_out).await });
    let (shim_in, mut shim_out) = split(shim);
    shim_hello(&mut shim_out, call()).await.unwrap();
    let (mut server_in, server_out) = split(server.recv().await.unwrap());
    let _: Work = wire::read_frame(&mut server_in).await.unwrap().unwrap();
    drop((shim_in, shim_out));
    let cancel: Input = wire::read_frame(&mut server_in).await.unwrap().unwrap();
    assert!(matches!(cancel.kind, Some(input::Kind::Cancel(_))), "{cancel:?}");
    drop(server_out);
    drop(server_in);
    tokio::time::timeout(Duration::from_secs(5), relay).await.unwrap().unwrap();
}

/// The work's socket sits in the socket directory, outside the part agents reach (FR-A11), it and
/// the work's shim directory are reachable by the node's user alone, and
/// both are gone once the work is released; a call on it reaches the server with that work.
#[tokio::test]
async fn fr_x8_a_works_socket_is_owner_only_and_gone_after_release() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let dir = ScratchSocketDir::new();
    let (shims, open, mut server) = shims(dir.path());
    let env = shims.prepare(&WORK, &clis(&["gh"]), None, open).unwrap();
    let socket = PathBuf::from(&env[ENV_SOCKET]);
    let shim_dir = dir.path().join(hex::encode(WORK));
    assert_eq!(socket.parent(), Some(dir.path()), "the socket is outside `agent/`");
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert!(std::fs::metadata(&socket).unwrap().file_type().is_socket());
    assert_eq!(mode(&socket), 0o600, "the socket is owner-only");
    assert_eq!(mode(&shim_dir), 0o700, "the work's directory is owner-only");
    assert_eq!(mode(dir.path()), 0o700, "the shims' root is owner-only");

    let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
    let (_shim_in, mut shim_out) = stream.into_split();
    shim_hello(&mut shim_out, call()).await.unwrap();
    let stream = tokio::time::timeout(Duration::from_secs(5), server.recv()).await.unwrap().unwrap();
    let (mut server_in, _server_out) = split(stream);
    let work: Work = wire::read_frame(&mut server_in).await.unwrap().unwrap();
    let Some(wire::work::Kind::ServerCli(got)) = work.kind else { panic!("{work:?}") };
    assert_eq!(got.origin, WORK.to_vec(), "the socket names the work");

    shims.release(&WORK);
    assert!(!socket.exists() && !shim_dir.exists(), "the socket and its directory are gone");
    tokio::task::yield_now().await;
    assert!(tokio::net::UnixStream::connect(&socket).await.is_err(), "nothing accepts on it any more");
}

/// A state directory longer than a socket path may be still gets its shims and socket: the socket
/// is in the socket directory (FR-D3a), and two works have two.
#[tokio::test]
async fn fr_d3a_a_deep_state_directory_still_gets_its_sockets() {
    let dir = ScratchSocketDir::new();
    let state = dir.path().join("d".repeat(120));
    let (open, _server) = opener();
    let shims = ServerCliShims::for_node(&state, Some(dir.path().to_path_buf()), PathBuf::from("/bin/echo"));
    let first = shims.prepare(&WORK, &clis(&["gh"]), None, open.clone()).unwrap();
    let second = shims.prepare(&[8; 16], &clis(&["gh"]), None, open).unwrap();
    assert_ne!(first[ENV_SOCKET], second[ENV_SOCKET]);
    for env in [&first, &second] {
        assert!(tokio::net::UnixStream::connect(&env[ENV_SOCKET]).await.is_ok());
    }
    assert!(state.join("server-cli").join(hex::encode(WORK)).join("gh").is_symlink());
}

#[test]
fn fr_x8_refusals_end_the_shim_with_the_shell_codes() {
    assert_eq!(refusal_exit_code(&wire::refused(RefusalCode::AccessDenied, "")), 126);
    assert_eq!(refusal_exit_code(&wire::refused(RefusalCode::NotFound, "")), 127);
    assert_eq!(refusal_exit_code(&wire::refused(RefusalCode::UnknownOrigin, "")), 1);
}

#[tokio::test]
async fn fr_x8_a_call_from_outside_the_project_folder_is_refused_on_the_node() {
    let (open, mut server) = opener();
    let origin = origin(&WORK, open);
    for outside in ["/home/me", "/home/me/app/../other", "/tmp"] {
        let (shim, node_end) = duplex(1 << 16);
        let (node_in, node_out) = split(node_end);
        let relay = tokio::spawn({
            let origin = origin.clone();
            async move { origin.relay_call(node_in, node_out).await }
        });
        let (mut shim_in, mut shim_out) = split(shim);
        shim_hello(&mut shim_out, call_from(outside)).await.unwrap();
        let answer: Output = wire::read_frame(&mut shim_in).await.unwrap().unwrap();
        let Some(output::Kind::Refused(refused)) = answer.kind else { panic!("{answer:?}") };
        assert_eq!(refused.code(), RefusalCode::ForbiddenPath, "{outside}");
        relay.await.unwrap();
    }
    assert!(server.try_recv().is_err(), "nothing reached the server");
}

#[test]
fn fr_x8_the_directory_is_relative_to_the_project_root() {
    let root = Path::new(ROOT);
    assert_eq!(relative_to(root, root), Some(String::new()));
    assert_eq!(relative_to(root, Path::new("/home/me/app/./src/lib")), Some("src/lib".into()));
    assert_eq!(relative_to(root, Path::new("/home/me/app/../x")), None);
    assert_eq!(relative_to(root, Path::new("/home/me/apple")), None);
}

/// Each work's calls go back on the connection that work came in on: the opener its prepare
/// was given, reached through that work's own socket.
#[tokio::test]
async fn fr_x8_a_call_opens_its_stream_on_the_connection_of_its_work() {
    let dir = ScratchSocketDir::new();
    let (shims, first, mut first_server) = shims(dir.path());
    let (second, mut second_server) = opener();
    const OTHER: [u8; 16] = [9; 16];
    let first_env = shims.prepare(&WORK, &clis(&["gh"]), None, first).unwrap();
    let env = shims.prepare(&OTHER, &clis(&["gh"]), None, second).unwrap();
    assert_ne!(first_env[ENV_SOCKET], env[ENV_SOCKET], "each work has its own socket");
    let stream = tokio::net::UnixStream::connect(&env[ENV_SOCKET]).await.unwrap();
    let (_shim_in, mut shim_out) = stream.into_split();
    shim_hello(&mut shim_out, call()).await.unwrap();
    let stream = tokio::time::timeout(Duration::from_secs(5), second_server.recv()).await.unwrap().unwrap();
    let (mut server_in, _server_out) = split(stream);
    let work: Work = wire::read_frame(&mut server_in).await.unwrap().unwrap();
    let Some(wire::work::Kind::ServerCli(got)) = work.kind else { panic!("{work:?}") };
    assert_eq!(got.origin, OTHER.to_vec());
    assert!(first_server.try_recv().is_err(), "the other work's connection was not used");
    shims.release(&WORK);
    shims.release(&OTHER);
}
