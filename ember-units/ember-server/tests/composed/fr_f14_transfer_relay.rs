//! File transfer relayed to a computer's node as transfer work (SPEC `FR-F14`, `FR-X9d`, `FR-F6`,
//! `FR-F15`, #773), through the in-memory fake transport against a real ember node.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::transfers::{Offer, Offered, ReceivePolicy};
use ember_network::transfer::store::DeclaredFile;
use ember_server::computers::{self, Computers, Registry};
use ember_network::transport::mem::MemNetwork;
use ember_network::Network;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const TOKEN: &str = "node-token";

struct Fx {
    app: axum::Router,
    pi: String,
    node: Node,
    node_state: PathBuf,
    server_data: PathBuf,
    _node_t: Network,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
}

async fn call(app: &axum::Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(match body {
            Some(v) => Body::from(serde_json::to_vec(&v).unwrap()),
            None => Body::empty(),
        })
        .unwrap();
    let resp = tokio::time::timeout(Duration::from_secs(20), app.clone().oneshot(req)).await.unwrap().unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn hex256(data: &[u8]) -> String {
    let d = Sha256::digest(data);
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(files_under(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

async fn start() -> Fx {
    start_with(ReceivePolicy::Owner).await
}

async fn start_with(receive: ReceivePolicy) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("root");
    let node_state = base.join("node-state");
    let server_data = base.join("server-data");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&server_data).unwrap();

    let net = MemNetwork::new();
    let (server_t, node_t) = (Network::in_memory(&net), Network::in_memory(&net));
    let node = Node::new(NodeConfig { state_dir: Some(node_state.clone()), receive, ..NodeConfig::new(TOKEN, vec![root]) }).unwrap();
    node_t.gate().allow(server_t.peer_id());
    tokio::spawn(ember_node::work::serve(&node_t, node.clone()).unwrap());

    let computers = Computers::with_transport(
        Registry::open_in_memory().unwrap(),
        computers::connector(Some(server_t.clone())),
        None,
        Some(server_t),
    );
    let pi = computers.register("pi", &node_t.local_addr()).unwrap().id;
    let work = computers.work(&pi).unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while work.describe().await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let app = computers::transfers::router(computers);
    Fx { app, pi, node, node_state, server_data, _node_t: node_t, _net: net, _dir: dir }
}

fn chunk_body(data: &[u8], offset: u64) -> Value {
    json!({
        "file": 0,
        "offset": offset,
        "data_base64": base64::engine::general_purpose::STANDARD.encode(data),
        "sha256": hex256(data),
    })
}

#[tokio::test]
async fn fr_f14_a_relayed_transfer_lands_on_the_node_and_nothing_on_the_server() {
    let f = start().await;
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let pre = format!("/api/computers/{}/transfers", f.pi);
    let (st, v) = call(
        &f.app,
        "POST",
        &format!("{pre}/offers"),
        Some(json!({ "from": "MacBook", "files": [{ "name": "film.mov", "size": data.len(), "sha256": hex256(&data) }] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    assert_eq!(v["status"], "accepted", "an owner offer to an owned computer is accepted at once: {v}");
    let id = v["id"].as_str().unwrap().to_string();

    // Send half, then ask where to continue, as a sender after a dropped connection does.
    let half = 150_000;
    for (i, part) in data[..half].chunks(50_000).enumerate() {
        let (st, v) = call(&f.app, "POST", &format!("{pre}/{id}/chunks"), Some(chunk_body(part, (i * 50_000) as u64))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    let (st, v) = call(&f.app, "GET", &format!("{pre}/{id}/resume-offset/0"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["offset"], half);
    let (st, v) = call(&f.app, "POST", &format!("{pre}/{id}/chunks"), Some(chunk_body(&data[half..], half as u64))).await;
    assert_eq!(st, StatusCode::OK, "{v}");

    // A chunk past the end of the file is refused by the node.
    let (st, v) = call(&f.app, "POST", &format!("{pre}/{id}/chunks"), Some(chunk_body(b"x", data.len() as u64))).await;
    assert!(st.is_client_error(), "{st} {v}");

    let (st, v) = call(&f.app, "POST", &format!("{pre}/{id}/complete"), None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["stored"][0]["sha256"], hex256(&data));
    assert_eq!(std::fs::read(f.node_state.join("received/film.mov")).unwrap(), data);
    assert!(files_under(&f.server_data).is_empty(), "the server stores nothing (FR-F6)");

    let (st, v) = call(&f.app, "GET", &pre, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["history"][0]["result"], "done");
}

#[tokio::test]
async fn fr_f14_a_body_over_4_mib_is_refused_and_a_256_kib_chunk_passes() {
    const CHUNK: usize = 256 * 1024;
    const LIMIT: usize = 4 * 1024 * 1024;
    let f = start().await;
    let data: Vec<u8> = (0..2 * CHUNK).map(|i| (i % 251) as u8).collect();
    let pre = format!("/api/computers/{}/transfers", f.pi);
    let offer = json!({ "from": "MacBook", "files": [{ "name": "a.bin", "size": data.len(), "sha256": hex256(&data) }] });
    let (st, v) = call(&f.app, "POST", &format!("{pre}/offers"), Some(offer)).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    let chunks = format!("{pre}/{id}/chunks");

    let (st, v) = call(&f.app, "POST", &chunks, Some(chunk_body(&data[..CHUNK], 0))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["done"], CHUNK);

    // The second chunk in a body of exactly `len` bytes, filled up by a field nobody reads.
    let padded = |len: usize| {
        let mut body = chunk_body(&data[CHUNK..], CHUNK as u64);
        body["pad"] = json!("");
        let short = len - serde_json::to_vec(&body).unwrap().len();
        body["pad"] = json!("x".repeat(short));
        assert_eq!(serde_json::to_vec(&body).unwrap().len(), len);
        body
    };
    let (st, _) = call(&f.app, "POST", &chunks, Some(padded(LIMIT + 1))).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    let (st, v) = call(&f.app, "GET", &format!("{pre}/{id}/resume-offset/0"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["offset"], CHUNK, "the refused body wrote nothing");
    let (st, v) = call(&f.app, "POST", &chunks, Some(padded(LIMIT))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["done"], data.len());
}

#[tokio::test]
async fn fr_f14_the_server_marks_relayed_offers_as_the_owners_even_if_the_body_says_otherwise() {
    let f = start().await;
    let pre = format!("/api/computers/{}/transfers", f.pi);
    let (st, v) = call(
        &f.app,
        "POST",
        &format!("{pre}/offers"),
        Some(json!({ "from": "MacBook", "owner": false, "files": [{ "name": "a", "size": 1 }] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    assert_eq!(v["status"], "accepted");
}

#[tokio::test]
async fn fr_f15_a_non_owner_offer_waits_until_the_relay_accepts_it() {
    let f = start().await;
    // Not through the server relay: an offer without the owner mark, as a non-owner path would send.
    let offered = f
        .node
        .transfers()
        .offer(Offer {
            from: "Guest".into(),
            peer_id: None,
            files: vec![DeclaredFile { name: "a".into(), size: 1, sha256: None }],
            owner: false,
        })
        .unwrap();
    let Offered::Waiting(pending) = offered else { panic!("an offer without the owner mark waits") };
    let oid = pending.id;
    let pre = format!("/api/computers/{}/transfers", f.pi);
    let (st, snap) = call(&f.app, "GET", &pre, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(snap["pending_offers"][0]["id"], oid.as_str());
    assert!(!f.node_state.join("received/.partial").exists());
    let (st, accepted) = call(&f.app, "POST", &format!("{pre}/offers/{oid}/accept"), None).await;
    assert_eq!(st, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["id"], oid.as_str());
    assert_eq!(accepted["state"], "sending");
    let (st, snap) = call(&f.app, "GET", &pre, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(snap["pending_offers"], json!([]));
    assert_eq!(snap["transfers"][0]["id"], oid.as_str());
}

#[tokio::test]
async fn fr_f15_ask_waits_for_the_relay_to_decline_an_owner_offer() {
    let f = start_with(ReceivePolicy::Ask).await;
    let pre = format!("/api/computers/{}/transfers", f.pi);
    let (status, offered) = call(
        &f.app, "POST", &format!("{pre}/offers"),
        Some(json!({ "from": "MacBook", "files": [{ "name": "a", "size": 1 }] })),
    ).await;
    assert_eq!(status, StatusCode::CREATED, "{offered}");
    assert_eq!(offered["status"], "offered");
    assert_eq!(offered["offer"]["owner"], true);
    let oid = offered["id"].as_str().unwrap();
    assert!(!f.node_state.join("received/.partial").exists());

    let (status, declined) = call(&f.app, "POST", &format!("{pre}/offers/{oid}/decline"), None).await;
    assert_eq!(status, StatusCode::OK, "{declined}");
    assert_eq!(declined["id"], oid);
    assert_eq!(declined["result"], "declined");
    let (status, snapshot) = call(&f.app, "GET", &pre, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snapshot["pending_offers"], json!([]));
    assert_eq!(snapshot["transfers"], json!([]));
    assert_eq!(snapshot["history"][0], declined);
    assert!(!f.node_state.join("received/.partial").exists());
    assert!(!f.node_state.join("received/a").exists());

    let (status, missing) = call(&f.app, "POST", &format!("{pre}/offers/{oid}/accept"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["code"], "not_found");
}

#[tokio::test]
async fn fr_f14_unknown_local_and_bad_ids_are_refused() {
    let f = start().await;
    let (st, _) = call(&f.app, "GET", "/api/computers/nope/transfers", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call(&f.app, "GET", "/api/computers/local/transfers", None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(&f.app, "POST", &format!("/api/computers/{}/transfers/a.b/complete", f.pi), None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(&f.app, "POST", &format!("/api/computers/{}/transfers/tr-1/explode", f.pi), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn fr_x9d_the_relay_checks_the_chunk_hash() {
    let f = start().await;
    let data = b"hello, node".to_vec();
    let pre = format!("/api/computers/{}/transfers", f.pi);
    let (st, v) = call(
        &f.app,
        "POST",
        &format!("{pre}/offers"),
        Some(json!({ "from": "MacBook", "files": [{ "name": "a.txt", "size": data.len(), "sha256": hex256(&data) }] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();

    // The client's chunk hash covers its leg to the server: a wrong one never reaches the node.
    let mut bad = chunk_body(&data, 0);
    bad["sha256"] = json!(hex256(b"something else"));
    let (st, v) = call(&f.app, "POST", &format!("{pre}/{id}/chunks"), Some(bad)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(v["code"], "bad_request");
    assert!(v["error"].as_str().unwrap().contains("SHA-256 mismatch"), "{v}");
    let (st, v) = call(&f.app, "GET", &format!("{pre}/{id}/resume-offset/0"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["offset"], 0, "nothing was written");

    let (st, v) = call(&f.app, "POST", &format!("{pre}/{id}/chunks"), Some(chunk_body(&data, 0))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["done"], data.len());
    assert_eq!(v["state"], "sending");
    let (st, v) = call(&f.app, "POST", &format!("{pre}/{id}/complete"), None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(std::fs::read(f.node_state.join("received/a.txt")).unwrap(), data);

    let (st, v) = call(&f.app, "GET", &format!("{pre}/history"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v[0]["result"], "done");
    let (st, v) = call(&f.app, "DELETE", &format!("{pre}/history"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["cleared"], true);
    let (_, v) = call(&f.app, "GET", &format!("{pre}/history"), None).await;
    assert_eq!(v, json!([]));
}

#[tokio::test]
async fn fr_x9d_the_relay_answers_507_for_no_space() {
    let f = start().await;
    f.node.transfers().set_free_space(Arc::new(|_| Some(0)));
    let pre = format!("/api/computers/{}/transfers", f.pi);
    let (st, v) = call(&f.app, "POST", &format!("{pre}/offers"), Some(json!({ "from": "MacBook", "files": [{ "name": "a", "size": 5 }] }))).await;
    assert_eq!(st, StatusCode::INSUFFICIENT_STORAGE, "{v}");
    assert_eq!(v["code"], "no_space");
    assert!(v["error"].as_str().unwrap().contains("NoSpace"), "{v}");
    let (st, v) = call(&f.app, "POST", &format!("{pre}/tr-unknown/pause"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{v}");
    assert_eq!(v["code"], "not_found");
}
