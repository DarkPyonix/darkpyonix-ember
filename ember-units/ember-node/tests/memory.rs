//! FR-X5 / NFR-X1: the daemon's memory stays bounded however many sessions use it.
//!
//! The node runs in this test process on the in-memory transport, so the process RSS is the
//! daemon's RSS plus the test client's. Each "session" is one round of file write, read, stat and
//! list, the file work an agent session sends (FR-X9j; commands, FR-X9b, are not part of this
//! round). No new dependencies: RSS comes from
//! `/proc/self/status` on Linux and `ps -o rss=` elsewhere (macOS); CPU time from `getrusage`.
//!
//! `bounded_rss_over_many_sessions` is the CI gate with a generous budget (the budget is
//! [provisional] in SPEC FR-X5). `record_per_session_cost` is built only with the feature
//! `measure` (SPEC FR-D6): it prints per-session memory and CPU as CSV for the measurement (#81)
//! and asserts the same FR-X5 budget over its longer run. The Node measurements job of `test.yml`
//! runs it in a release build, as SPEC FR-X5 measured it:
//! `cargo test --locked --release --features measure --test memory -- --nocapture`.

use std::path::PathBuf;
use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerGate};
use ember_network::work::client::WorkClient;
use ember_network::work::{FsRead, FsWrite};
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::work as node_work;

const TOKEN: &str = "test-token";
/// Growth allowed between the warmed-up baseline and the end of the run. Allocator noise on
/// either OS is a few MiB; a leak per session would be far above this over 300 sessions.
const BUDGET_KIB: u64 = 64 * 1024;

/// Resident set size of this process in KiB.
fn rss_kib() -> u64 {
    if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
        for line in s.lines() {
            if let Some(v) = line.strip_prefix("VmRSS:") {
                return v.trim().trim_end_matches("kB").trim().parse().expect("VmRSS number");
            }
        }
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps available");
    String::from_utf8_lossy(&out.stdout).trim().parse().expect("ps rss number")
}

/// User plus system CPU time of this process, in milliseconds.
#[cfg(feature = "measure")]
fn cpu_ms() -> u64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let tv = |t: libc::timeval| t.tv_sec as u64 * 1000 + t.tv_usec as u64 / 1000;
    tv(ru.ru_utime) + tv(ru.ru_stime)
}

struct Fixture {
    client: WorkClient,
    root: PathBuf,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()])).unwrap();
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(node_work::serve(&node_t, node, gate).unwrap());
    let client = WorkClient::new(Dialer::new(server_t), node_t.peer_id());
    Fixture { client, root, _net: net, _dir: dir }
}

/// One session's worth of requests.
async fn session(f: &Fixture, n: usize) {
    tokio::time::timeout(Duration::from_secs(30), async {
        let path = f.root.join(format!("s{}.txt", n % 8)).display().to_string();
        f.client.fs_write(FsWrite { path: path.clone(), ..Default::default() }, &vec![b'x'; 64 * 1024]).await.unwrap();
        let r = f.client.fs_read(FsRead { path: path.clone(), offset: 0, len: None, hash: true }).await.unwrap();
        assert!(!r.data.is_empty());
        f.client.fs_stat(path).await.unwrap();
        f.client.fs_list(f.root.display().to_string()).await.unwrap();
    })
    .await
    .expect("session timed out");
}

#[tokio::test]
async fn bounded_rss_over_many_sessions() {
    let f = start().await;
    for n in 0..40 {
        session(&f, n).await;
    }
    let baseline = rss_kib();
    for n in 0..300 {
        session(&f, n).await;
    }
    let after = rss_kib();
    let growth = after.saturating_sub(baseline);
    assert!(
        growth <= BUDGET_KIB,
        "RSS grew {growth} KiB over 300 sessions (baseline {baseline} KiB, after {after} KiB, budget {BUDGET_KIB} KiB)"
    );
}

/// Records RSS and CPU per batch of sessions as CSV on stdout, for the real measurement, and
/// holds the FR-X5 budget: after the first 50 sessions (at least the 40-session warm-up of
/// `bounded_rss_over_many_sessions`), RSS grows by at most `BUDGET_KIB` however many follow.
#[cfg(feature = "measure")]
#[tokio::test]
async fn record_per_session_cost() {
    let f = start().await;
    println!("sessions,rss_kib,cpu_ms");
    println!("0,{},{}", rss_kib(), cpu_ms());
    let mut done = 0;
    let mut warm = None;
    let mut last = 0;
    for batch in [10, 40, 50, 100, 300, 500] {
        for _ in 0..batch {
            session(&f, done).await;
            done += 1;
        }
        last = rss_kib();
        println!("{done},{last},{}", cpu_ms());
        if done == 50 {
            warm = Some(last);
        }
    }
    let warm = warm.expect("a batch ends at 50 sessions");
    let growth = last.saturating_sub(warm);
    println!("FR-X5: RSS grew {growth} KiB from session 50 to session {done} (budget {BUDGET_KIB} KiB)");
    assert!(
        growth <= BUDGET_KIB,
        "RSS grew {growth} KiB from session 50 to {done} (after 50: {warm} KiB, end: {last} KiB, budget {BUDGET_KIB} KiB)"
    );
}
