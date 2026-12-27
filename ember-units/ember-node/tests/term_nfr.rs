//! NFR-P1 measurement (SPEC §P): idle-session memory and attach-to-snapshot latency.
//!
//! A measurement target, built only with the feature `measure` (SPEC FR-D6): the memory test takes
//! about 15 s and both are sensitive to machine load, so they run one at a time. Each prints its
//! figure and asserts the NFR-P1 bound (at most 2 MiB per idle session, attach to snapshot in at
//! most 500 ms). The Node measurements job of `test.yml` runs them as a gate in a release build:
//! `cargo test --locked --release --features measure --test term_nfr -- --nocapture --test-threads=1`.
//!
//! Scope: **in-memory transport only.** The 500 ms bound is asserted for the server's work client
//! on the in-memory transport (terminal work, SPEC FR-X9b); a LAN is not measured here and the
//! result must not be reported as a LAN result. Memory is the RSS
//! growth of this test process, which holds the node in-process; the shells and their core
//! keepers (FR-P9) are separate processes and are not counted ("beyond the shell itself").

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ember_network::work::client::WorkClient;
use ember_network::work::{term_create, term_event, Argv, PtySize, TermAttach, TermCreate, TermOrigin};
use ember_node::config::NodeConfig;

#[path = "common/term_server.rs"]
mod term_server;
use term_server::{CoreKeepers, TermServer};
#[path = "common/proc_stats.rs"]
mod proc_stats;

const TOKEN: &str = "test-token";
const SESSIONS: usize = 50;
const BYTES_PER_SESSION_LIMIT: u64 = 2 * 1024 * 1024;
const ATTACH_LIMIT: Duration = Duration::from_millis(500);
/// Housekeeping compacts a session after it has been idle this long (`IDLE_COMPACT_MS`), plus slack.
const IDLE_WAIT: Duration = Duration::from_secs(15);

struct Fixture {
    client: WorkClient,
    root: PathBuf,
    _node: TermServer,
    _dir: tempfile::TempDir,
    /// The core keepers (FR-P9); dropped after the node, which kills them.
    _keepers: CoreKeepers,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = plain(dir.path().canonicalize().unwrap());
    let root = base.join("root");
    let state = base.join("s");
    std::fs::create_dir_all(&root).unwrap();
    let keepers = CoreKeepers::new();
    let cfg = NodeConfig { state_dir: Some(state), ..NodeConfig::new(TOKEN, vec![root.clone()]) };
    let (client, node) = TermServer::start(cfg, &keepers).await;
    Fixture { client, root, _node: node, _dir: dir, _keepers: keepers }
}

/// The shell a session runs: `/bin/sh` on Unix; on Windows the node's default shell (`COMSPEC`),
/// which `None` selects.
fn shell() -> Option<term_create::Program> {
    (!cfg!(windows)).then(|| term_create::Program::Argv(Argv { args: vec!["/bin/sh".to_string()] }))
}

/// A path without the `\\?\` prefix `canonicalize` adds on Windows, which `cmd.exe` refuses as a
/// working directory.
fn plain(path: PathBuf) -> PathBuf {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if cfg!(windows) => PathBuf::from(rest),
        _ => path,
    }
}

/// What a terminal reads as Enter: `\r` under ConPTY, and a Unix tty maps it to a newline too.
const ENTER: &str = "\r";

fn req(root: &Path) -> TermCreate {
    let mut env = std::collections::HashMap::new();
    env.insert("PS1".to_string(), "$ ".to_string());
    TermCreate {
        program: shell(),
        cwd: root.display().to_string(),
        env,
        size: Some(PtySize { rows: 24, cols: 80 }),
        origin: TermOrigin::IdeVscode as i32,
        project: Some(root.display().to_string()),
        ..Default::default()
    }
}

fn hello(id: &str) -> TermAttach {
    TermAttach {
        id: id.into(),
        device: "nfr".into(),
        kind: Some("test".into()),
        size: Some(PtySize { rows: 24, cols: 80 }),
        active: true,
        ..Default::default()
    }
}

/// Resident set size of this process in bytes (the working set on Windows).
fn rss_bytes() -> u64 {
    proc_stats::own().rss_kib * 1024
}

#[tokio::test]
async fn fifty_idle_sessions_cost_under_2_mb_each() {
    let f = start().await;
    // Warm up allocators, the thread pool and the first shell so the delta is per session.
    f.client.term_create(req(&f.root)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = rss_bytes();

    for _ in 0..SESSIONS {
        f.client.term_create(req(&f.root)).await.unwrap();
    }
    // Let every shell print its prompt, then go idle so `Screen::compact` runs.
    tokio::time::sleep(IDLE_WAIT).await;
    let after = rss_bytes();

    let delta = after.saturating_sub(before);
    let per = delta / SESSIONS as u64;
    println!("NFR-P1 memory: {SESSIONS} idle sessions, RSS delta {delta} B, {per} B per session (limit {BYTES_PER_SESSION_LIMIT} B)");
    assert!(per <= BYTES_PER_SESSION_LIMIT, "{per} B per idle session exceeds 2 MB");
}

#[tokio::test]
async fn attach_to_snapshot_is_under_500_ms_on_the_in_memory_transport() {
    let f = start().await;
    let t = f.client.term_create(req(&f.root)).await.unwrap().term.unwrap();
    // A screen with something on it, so the snapshot is not trivially empty.
    let mut a = f.client.term_attach(hello(&t.id)).await.unwrap();
    a.sender().input(format!("echo nfr-ready{ENTER}").as_bytes()).await.unwrap();
    let mut out = String::new();
    while !out.contains("nfr-ready") {
        match a.recv().await.unwrap() {
            Some(term_event::Kind::Output(output)) => out.push_str(&String::from_utf8_lossy(&output.data)),
            Some(term_event::Kind::Snapshot(snapshot)) => out.push_str(&String::from_utf8_lossy(&snapshot.data)),
            Some(_) => {}
            None => panic!("closed before output"),
        }
    }
    a.sender().detach().await.unwrap();

    let mut worst = Duration::ZERO;
    for _ in 0..10 {
        let start = Instant::now();
        let mut b = f.client.term_attach(hello(&t.id)).await.unwrap();
        loop {
            match tokio::time::timeout(Duration::from_secs(5), b.recv()).await.expect("no snapshot in 5 s").unwrap() {
                Some(term_event::Kind::Snapshot(_)) => break,
                Some(_) => {}
                None => panic!("closed before snapshot"),
            }
        }
        worst = worst.max(start.elapsed());
        b.sender().detach().await.unwrap();
    }
    println!("NFR-P1 attach (in-memory transport, not a LAN figure): worst of 10 = {worst:?} (limit {ATTACH_LIMIT:?})");
    assert!(worst <= ATTACH_LIMIT, "attach to snapshot took {worst:?} on the in-memory transport");
}
