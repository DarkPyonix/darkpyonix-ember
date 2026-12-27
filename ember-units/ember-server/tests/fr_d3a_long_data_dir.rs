//! FR-D3a: a data folder longer than a unix socket path may be does not stop an agent (#1550).
//! The agent here is a script that speaks Claude Code's protocol; no model is called.

#![cfg(unix)]

mod shim_guard;

use std::path::Path;
use std::time::Duration;

use ember_platform::test_support::ScratchSocketDir;
use serde_json::{json, Value};
use shim_guard::ShimGuard;

#[tokio::test]
async fn fr_d3a_an_agent_starts_with_a_data_dir_over_the_socket_limit() {
    let dir = ScratchSocketDir::new();
    let sockets = ScratchSocketDir::new();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("proj")).unwrap();
    let data = dir.path().join("d".repeat(ember_platform::socket::max_path_len()));
    // The agent outlives the server (FR-S8), so its end is this test's to see to.
    let _guard = ShimGuard::new(&[&data.join("shims")]);
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let agent = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude/fake-claude.sh");
    let _server = tokio::process::Command::new(env!("CARGO_BIN_EXE_ember-server"))
        .current_dir(dir.path())
        .env("HOME", &home)
        .env("EMBER_DATA_DIR", &data)
        .env(ScratchSocketDir::ENV, sockets.path())
        .env("EMBER_LISTEN", format!("127.0.0.1:{port}"))
        .env("EMBER_TRANSPORT", "0")
        .env("EMBER_KEYSTORE", "file")
        .env("EMBER_CLAUDE_BIN", &agent)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let http = reqwest::Client::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        while !http.get(format!("{base}/api/health")).send().await.is_ok_and(|r| r.status().is_success()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the server did not become ready");
    let token = std::fs::read_to_string(data.join("server-token")).unwrap().trim().to_owned();

    let created = http
        .post(format!("{base}/api/sessions"))
        .bearer_auth(&token)
        .json(&json!({ "project": "proj", "agent": "claude-code", "chat_mode": "agent", "cwd": home.join("proj") }))
        .send()
        .await
        .unwrap();
    assert!(created.status().is_success(), "{}", created.text().await.unwrap());
    let session: Value = created.json().await.unwrap();
    let id = session["id"].as_str().unwrap();

    let sent = http
        .post(format!("{base}/api/sessions/{id}/messages"))
        .bearer_auth(&token)
        .json(&json!({ "text": "hello" }))
        .send()
        .await
        .unwrap();
    let status = sent.status();
    assert!(status.is_success(), "{status}: {}", sent.text().await.unwrap());

    let bridges = || {
        std::fs::read_dir(sockets.path().join("agent"))
            .map(|entries| entries.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("bridge-")).count())
            .unwrap_or(0)
    };
    assert_eq!(bridges(), 1, "the exec bridge listens in the socket directory");

    // The agent ends when it can read nothing more; the guard sees that nothing is left.
    let shims = ember_server::session_shim::scan(&data.join("shims"));
    assert_eq!(shims.len(), 1, "{shims:?}");
    // SAFETY: a plain signal to the shim this test's server started.
    unsafe { libc::kill(shims[0].shim_pid as libc::pid_t, libc::SIGKILL) };
}
