//! FR-S8 (#1592): the server program, stopped as a service manager stops it, stores no end for a turn
//! whose agent it stops hearing while it stops. The next server finds out what became of the agent.
//! The agent is a script that speaks Claude Code's protocol; no model is called.
//!
//! Usually the loss and the end of the process are too close together to see. Here a guest's
//! unfinished request keeps the stopping server waiting for up to 5 s, and in that time the test cuts
//! the agent off by killing its shim.

#![cfg(unix)]

mod shim_guard;

use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::Duration;

use ember_platform::test_support::ScratchSocketDir;
use ember_server::events::{AgentEvent, SessionStatus};
use ember_server::session_shim::scan;
use ember_server::store::Store;
use serde_json::{json, Value};
use shim_guard::ShimGuard;

async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

fn kill(pid: u32, signal: libc::c_int) {
    // SAFETY: a plain signal to a process this test started.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, signal) }, 0, "{}", std::io::Error::last_os_error());
}

#[tokio::test]
async fn fr_s8_the_server_program_stores_no_end_for_an_agent_it_loses_while_it_stops() {
    let dir = ScratchSocketDir::new();
    let sockets = ScratchSocketDir::new();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("proj")).unwrap();
    let data = dir.path().join("data");
    let shims = data.join("shims");
    let _guard = ShimGuard::new(&[&shims]);
    let (addr, guests): (SocketAddr, SocketAddr) = {
        let (a, b) = (TcpListener::bind("127.0.0.1:0").unwrap(), TcpListener::bind("127.0.0.1:0").unwrap());
        (a.local_addr().unwrap(), b.local_addr().unwrap())
    };
    let agent = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude/fake-claude-approval.sh");
    let mut server = tokio::process::Command::new(env!("CARGO_BIN_EXE_ember-server"))
        .current_dir(dir.path())
        .env("HOME", &home)
        .env("EMBER_DATA_DIR", &data)
        .env(ScratchSocketDir::ENV, sockets.path())
        .env("EMBER_LISTEN", addr.to_string())
        .env("EMBER_GUEST_LISTEN", guests.to_string())
        .env("EMBER_TRANSPORT", "0")
        .env("EMBER_HUB_URL", "off")
        .env("EMBER_KEYSTORE", "file")
        .env("EMBER_CLAUDE_BIN", &agent)
        .env_remove("EMBER_SESSION_SHIM")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    until("the server and its guest door", || {
        TcpStream::connect(addr).is_ok() && TcpStream::connect(guests).is_ok() && data.join("server-token").exists()
    })
    .await;
    let token = std::fs::read_to_string(data.join("server-token")).unwrap().trim().to_owned();

    let http = reqwest::Client::new();
    let created = http
        .post(format!("http://{addr}/api/sessions"))
        .bearer_auth(&token)
        .json(&json!({ "project": "proj", "agent": "claude-code", "chat_mode": "agent", "cwd": home.join("proj") }))
        .send()
        .await
        .unwrap();
    assert!(created.status().is_success(), "{}", created.text().await.unwrap());
    let session: Value = created.json().await.unwrap();
    let id = session["id"].as_str().unwrap();
    let sent = http
        .post(format!("http://{addr}/api/sessions/{id}/messages"))
        .bearer_auth(&token)
        .json(&json!({ "text": "hello" }))
        .send()
        .await
        .unwrap();
    assert!(sent.status().is_success(), "{}", sent.text().await.unwrap());

    let store = Store::open(&data.join("ember.db")).unwrap();
    let events = || store.events_after(id, 0).unwrap().into_iter().map(|e| e.event).collect::<Vec<_>>();
    until("the approval request", || events().iter().any(|e| matches!(e, AgentEvent::ApprovalRequested { .. }))).await;
    let shim = scan(&shims).into_iter().find(|m| m.session == id).expect("the agent runs under a shim").shim_pid;

    let mut guest = TcpStream::connect(guests).unwrap();
    guest.write_all(b"GET / HTTP/1.1\r\n").unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    kill(server.id().unwrap(), libc::SIGTERM);
    until("the server to take no more requests", || TcpStream::connect(addr).is_err()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    kill(shim, libc::SIGKILL);
    // Longer than a server needs to store an end: one without the fix has stored it by then.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(server.try_wait().unwrap().is_none(), "the server was still stopping when it lost its agent");
    let ended = tokio::time::timeout(Duration::from_secs(20), server.wait()).await.expect("the server stops").unwrap();
    assert!(ended.success(), "{ended}");

    let stored = events();
    assert!(!stored.iter().any(|e| matches!(e, AgentEvent::TurnEnded { .. } | AgentEvent::Error { .. })), "{stored:?}");
    assert_eq!(store.session(id).unwrap().unwrap().status, SessionStatus::WaitingForApproval);
}
