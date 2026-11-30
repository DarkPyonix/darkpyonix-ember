//! FR-X7: the node's metrics sample relayed under `/api/computers/{id}/metrics`, against a
//! real `ember_node` and a real server listener.

use std::sync::Arc;
use std::time::Duration;

use ember_node::api::{self, Node};
use ember_node::config::NodeConfig;
use ember_network::node_proto::MetricsSample;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::AgentAdapter;
use ember_server::computers::{self, Computers, Registry};
use ember_server::session::Sessions;
use ember_server::store::Store;
use serde_json::{json, Value};

const TOKEN: &str = "node-token";

async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), f).await.expect("timed out")
}

#[tokio::test]
async fn fr_x7_metrics_relay_returns_the_node_sample_and_errors_map() {
    within(async {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let node = Node::new(NodeConfig::new(TOKEN, vec![root])).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(api::serve(listener, node));

        let store = Arc::new(Store::open_in_memory().unwrap());
        let adapters: Vec<Arc<dyn AgentAdapter>> = vec![Arc::new(ScriptedAdapter)];
        let sessions = Sessions::new(store.clone(), adapters);
        let computers = Computers::new(Registry::new(store), computers::default_connector());
        let app = computers::metrics::router(computers.clone()).merge(computers::api::router(computers, sessions));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

        let c = reqwest::Client::new();
        let r = c
            .post(format!("{base}/api/computers"))
            .json(&json!({ "name": "box", "url": node_url, "token": TOKEN }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 201);
        let cid = r.json::<Value>().await.unwrap()["id"].as_str().unwrap().to_string();

        let r = c.get(format!("{base}/api/computers/{cid}/metrics?top=4")).send().await.unwrap();
        assert_eq!(r.status(), 200);
        let s: MetricsSample = r.json().await.unwrap();
        assert!(!s.cpu.cores.is_empty());
        assert!(s.processes.len() <= 4);
        assert_eq!(s.gpu.devices.is_empty(), s.gpu.reason.is_some());

        let r = c.get(format!("{base}/api/computers/nope/metrics")).send().await.unwrap();
        assert_eq!(r.status(), 404);
    })
    .await;
}

/// #981: the local computer (`local`) answers from the server's in-process node, not 400, and
/// carries the pids of the agents this server started (#389).
#[tokio::test]
async fn fr_x7_metrics_relay_answers_for_the_local_computer_from_the_in_process_node() {
    within(async {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let computers = Computers::new(Registry::new(store), computers::default_connector());
        let app = computers::metrics::router(computers);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

        // This test process stands in for an agent of session `fr-x7-local`.
        ember_server::agents::proc::note_agent_pid("fr-x7-local", std::process::id());

        let r = reqwest::get(format!("{base}/api/computers/{}/metrics?top=3", computers::LOCAL)).await.unwrap();
        assert_eq!(r.status(), 200);
        let s: MetricsSample = r.json().await.unwrap();
        assert!(!s.cpu.cores.is_empty());
        assert!(s.processes.len() <= 3);
        assert!(
            s.sessions.iter().any(|p| p.session == "fr-x7-local" && p.pid == std::process::id()),
            "{:?}",
            s.sessions
        );
        // Power is never invented. Off macOS there is no per-process energy API: empty with the
        // reason. On macOS (`proc_pid_rusage`, 2ac55109) a value is reported from the second sample
        // on, and each one is finite and not negative; no reason is given only when power is
        // reported (or the top list left out the processes that have it), as the node test
        // `fr_x7_sample_reports_chip_and_os_and_never_invents_power` checks.
        if cfg!(target_os = "macos") {
            assert!(s.processes.iter().all(|p| p.power_watts.is_none_or(|w| w.is_finite() && w >= 0.0)), "{:?}", s.processes);
            let any = s.processes.iter().any(|p| p.power_watts.is_some());
            assert!(s.power_reason.is_some() || any || s.process_count > 3, "no reason only when power is reported");
        } else {
            assert!(s.processes.iter().all(|p| p.power_watts.is_none()));
            assert!(s.power_reason.is_some());
        }
    })
    .await;
}

/// FR-X7a: `GET /api/computers/load` lists the local computer first, then every registered one,
/// with CPU and memory percent from one sample; a computer that does not answer is listed as
/// unreachable with no numbers.
#[tokio::test]
async fn fr_x7a_load_lists_every_computer_and_an_unreachable_one_without_numbers() {
    within(async {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let node = Node::new(NodeConfig::new(TOKEN, vec![root])).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(api::serve(listener, node));

        let store = Arc::new(Store::open_in_memory().unwrap());
        let computers = Computers::new(Registry::new(store), computers::default_connector());
        let up = computers.register("box", &node_url, TOKEN).unwrap();
        // Nothing listens on port 1.
        let down = computers.register("gone", "http://127.0.0.1:1", TOKEN).unwrap();
        let app = computers::metrics::router(computers);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

        let r = reqwest::get(format!("{base}/api/computers/load")).await.unwrap();
        assert_eq!(r.status(), 200);
        let v: Value = r.json().await.unwrap();
        let rows = v.as_array().unwrap();
        assert_eq!(rows.len(), 3, "{v}");
        assert_eq!(rows[0]["computer_id"], computers::LOCAL);
        for row in [&rows[0], rows.iter().find(|r| r["computer_id"] == up.id.as_str()).unwrap()] {
            assert_eq!(row["reachable"], true, "{row}");
            let cpu = row["cpu_percent"].as_f64().unwrap();
            assert!((0.0..=100.0).contains(&cpu), "{row}");
            let mem = row["memory_percent"].as_f64().unwrap();
            assert!(mem > 0.0 && mem <= 100.0, "{row}");
        }
        let gone = rows.iter().find(|r| r["computer_id"] == down.id.as_str()).unwrap();
        assert_eq!(gone["reachable"], false);
        assert!(gone["cpu_percent"].is_null() && gone["memory_percent"].is_null());
        assert!(gone["error"].as_str().is_some_and(|e| !e.is_empty()), "{gone}");
    })
    .await;
}

/// FR-X7a: the load in one sample: used over total memory, and nothing when the node reports
/// no memory.
#[test]
fn fr_x7a_load_of_a_sample_is_cpu_and_memory_percent() {
    use ember_network::node_proto::{CpuMetrics, GpuReport, MemoryMetrics};
    use ember_server::computers::metrics::ComputerLoad;
    let mut s = MetricsSample {
        at_ms: 1,
        cpu: CpuMetrics { total_percent: Some(37.5), cores: vec![37.5] },
        memory: Some(MemoryMetrics { total_bytes: 400, used_bytes: 100, swap_total_bytes: 0, swap_used_bytes: 0 }),
        disks: Vec::new(),
        network: Vec::new(),
        temperatures: Vec::new(),
        gpu: GpuReport { devices: Vec::new(), reason: None },
        processes: Vec::new(),
        process_count: 0,
        chip: None,
        os_name: None,
        os_version: None,
        power_reason: None,
        sessions: Vec::new(),
        fans: Vec::new(),
        fan_reason: None,
    };
    let l = ComputerLoad::of("c", &s);
    assert_eq!((l.cpu_percent, l.memory_percent, l.reachable), (Some(37.5), Some(25.0), true));
    s.memory = None;
    s.cpu.total_percent = None;
    let l = ComputerLoad::of("c", &s);
    assert_eq!((l.cpu_percent, l.memory_percent), (None, None));
}
