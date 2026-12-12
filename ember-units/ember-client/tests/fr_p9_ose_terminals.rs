//! SPEC FR-P9 acceptance (6), the Ember half (#1238): a terminal the OSE editor's
//! `vscode-darkpyonix` made is a core keeper, and the Ember client lists it with its origin IDE
//! (FR-P6) and kills it, end to end through the real ember-server binary and its local node.
//!
//! `.github/scripts/ose/terminals.sh` runs this test after its OSE part (window reload, editor
//! server restart, with only the DarkPyonix manager running), with the keeper still running:
//!
//! - `FR_P9_OSE_DARKPYONIX`: the core `darkpyonix` binary the editor's extension used;
//! - `FR_P9_OSE_HOME`: its `DARKPYONIX_HOME`, where the keeper is discovered;
//! - `FR_P9_OSE_TERM_ID`: the keeper's `term_id`;
//! - `FR_P9_OSE_PROJECT`: the workspace folder the extension gave as its project;
//! - `EMBER_SERVER_BIN`: the server binary (`server_bin`).
//!
//! Ignored by default; without `FR_P9_OSE_TERM_ID` it skips with a message.

#[path = "server_bin/mod.rs"]
mod server_bin;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ember_client::core::api::{Api, TermFilter};

/// `darkpyonix term list --json` with `home`: every keeper that answers discovery now.
fn keepers(bin: &Path, home: &Path) -> Vec<serde_json::Value> {
    let out = std::process::Command::new(bin)
        .args(["term", "list", "--json"])
        .env("DARKPYONIX_HOME", home)
        .output()
        .expect("run darkpyonix term list --json");
    assert!(out.status.success(), "darkpyonix term list --json: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("darkpyonix term list --json is not JSON ({e}): {text}"))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by .github/scripts/ose/terminals.sh, which opens the terminal in the OSE editor first"]
async fn fr_p9_the_client_lists_and_kills_a_vscode_terminal() {
    let Some(term_id) = std::env::var("FR_P9_OSE_TERM_ID").ok().filter(|v| !v.is_empty()) else {
        eprintln!("skipped: FR_P9_OSE_TERM_ID is not set (run .github/scripts/ose/terminals.sh)");
        return;
    };
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set with FR_P9_OSE_TERM_ID"));
    let bin = PathBuf::from(var("FR_P9_OSE_DARKPYONIX"));
    let home = PathBuf::from(var("FR_P9_OSE_HOME"));
    let project = var("FR_P9_OSE_PROJECT");

    let before = keepers(&bin, &home);
    let k = before.iter().find(|k| k["term_id"] == term_id.as_str()).unwrap_or_else(|| panic!("keeper {term_id} is not running: {before:?}"));
    assert_eq!(k["state"], "running", "{k}");

    // The server's local node runs the same `darkpyonix` with the same home, as on a machine where
    // the manager and Ember share one user.
    let opts = server_bin::Options {
        darkpyonix: Some(bin.clone()),
        env: vec![("DARKPYONIX_HOME".into(), home.display().to_string())],
        ..Default::default()
    };
    let Some(srv) = server_bin::start(opts).await else { return };
    let api = Api::with_token(&srv.url, Some(srv.token.clone())).unwrap();

    // The client's session list (FR-P6): this computer, this project, VS Code's terminals.
    let filter = TermFilter { project: Some(project.clone()), origin: Some("ide-vscode".into()), running: Some(true) };
    let end = tokio::time::Instant::now() + Duration::from_secs(60);
    let listed = loop {
        let list = api.computer_terms("local", &filter).await.unwrap();
        if let Some(t) = list.into_iter().find(|t| t.id == term_id) {
            break t;
        }
        assert!(tokio::time::Instant::now() < end, "the client never listed {term_id} as ide-vscode in {project}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    assert_eq!(listed.origin, "ide-vscode", "{listed:?}");
    assert_eq!(listed.project.as_deref(), Some(project.as_str()), "{listed:?}");
    assert_eq!(listed.state, "running", "{listed:?}");

    // The client's kill ends the keeper's program: the keeper reports `exited`, or no longer
    // answers discovery.
    api.computer_term_kill("local", &term_id, None).await.unwrap();
    let end = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let now = keepers(&bin, &home);
        match now.iter().find(|k| k["term_id"] == term_id.as_str()) {
            None => break,
            Some(k) if k["state"] == "exited" => break,
            Some(k) => assert!(tokio::time::Instant::now() < end, "keeper {term_id} still runs after the client's kill: {k}"),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let after = api.computer_terms("local", &filter).await.unwrap();
    assert!(after.iter().all(|t| t.id != term_id), "the running list still shows {term_id}: {after:?}");
    drop(srv);
}
