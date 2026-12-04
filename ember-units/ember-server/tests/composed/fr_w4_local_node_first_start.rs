//! SPEC FR-W4 step 6 (`INTENT.md` D65): the server's own computer starts like every other
//! computer. Its local node, composed into the server exactly as the binary composes it, runs the
//! first-start OSE install when its DarkPyonix manager has no OSE.
//!
//! The manager is a fake axum server whose `GET /api/editor` lists no runtime; the DarkPyonix CLI
//! is a fake script that logs its arguments. Not covered: a real manager and a real install.
#![cfg(unix)]

#[path = "compose/mod.rs"]
mod compose;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use ember_node::api::Node;
use ember_node::editor_manager::{EditorRelays, ManagerSource, OSE_RELEASE};
use ember_server::computers::{self, Computers, Registry};
use ember_server::store::Store;
use serde_json::json;

const MANAGER_TOKEN: &str = "manager-master-token";
const WAIT: Duration = Duration::from_secs(20);

/// A manager that answers `GET /api/editor` with no runtime installed.
async fn start_manager_without_ose() -> String {
    let app = Router::new().route(
        "/api/editor",
        get(|h: HeaderMap| async move {
            if h.get("authorization").and_then(|v| v.to_str().ok()) != Some(&format!("Bearer {MANAGER_TOKEN}")) {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            axum::Json(json!({ "runtimes": [], "default_runtime": "", "autostart": true })).into_response()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// A fake `darkpyonix` in `dir` that appends its arguments to the returned log.
fn fake_cli(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let log = dir.join("cli.log");
    let bin = dir.join("darkpyonix");
    std::fs::write(&bin, format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit 0\n", log.display())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    (bin, log)
}

fn cli_calls(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log).map(|t| t.lines().map(String::from).collect()).unwrap_or_default()
}

/// SPEC FR-W4 step 6: the local computer's node installs the pinned OSE release on its start when
/// the manager does not list `ose`, with no editor settings ever sent, as a standalone node does.
#[tokio::test(flavor = "multi_thread")]
async fn fr_w4_local_computer_first_start_installs_a_missing_ose() {
    let url = start_manager_without_ose().await;
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = fake_cli(dir.path());

    let store = Arc::new(Store::open_in_memory().unwrap());
    let c = Computers::new(Registry::new(store), computers::default_connector());
    let c = compose::composed_with(c, Default::default(), move |cfg| {
        let source = ManagerSource::fixed(url.clone(), MANAGER_TOKEN);
        Ok(Node::with_editor(cfg, Arc::new(EditorRelays::new(source)))?.with_darkpyonix_bin(bin.clone()))
    });
    let _local = c.start_local().unwrap();

    let deadline = Instant::now() + WAIT;
    while cli_calls(&log).is_empty() {
        assert!(Instant::now() < deadline, "the local computer never installed OSE at start");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(cli_calls(&log), [format!("editor install --runtime ose --release {OSE_RELEASE}")]);
}
