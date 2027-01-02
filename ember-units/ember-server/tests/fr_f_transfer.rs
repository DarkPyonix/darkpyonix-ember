//! Integration tests for server-side file transfer API (`FR-F1`..`FR-F10`, `#487`, `#527`).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use ember_server::devices::Devices;
use ember_server::store::Store;
use ember_server::transfers::{self, TransferManager};
use ember_network::transport::{PeerId, SecretKey};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

async fn call_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(match body {
            Some(v) => Body::from(serde_json::to_vec(&v).unwrap()),
            None => Body::empty(),
        })
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

/// An offer from `peer`, as the transport delivers it: the peer is the connection's.
async fn offer_from(app: &axum::Router, peer: PeerId, body: Value) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method("POST")
        .uri("/api/transfers/offers")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(peer));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn hex_sha256(data: &[u8]) -> String {
    data.iter()
        .fold(Sha256::new(), |mut h, b| {
            h.update([*b]);
            h
        })
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn fr_f3_f5_f8_f9_offer_accept_chunk_resume_collision_and_mode_0644() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let devices = Devices::open(store).unwrap();
    let peer = SecretKey::generate().peer_id();
    devices.add(peer, "BREW iPhone").unwrap();

    let mgr = TransferManager::new(dir.path(), Some(devices), None);
    let app = transfers::router(mgr);

    // 1. Offer a file with path traversal and executable name (`../.run.sh`).
    let payload = b"#!/bin/sh\necho hello\n";
    let sha = hex_sha256(payload);
    let (st, created) = offer_from(&app, peer, json!({
            "from": "BREW iPhone",
            "files": [{ "name": "../.run.sh", "size": payload.len(), "sha256": sha }]
        }))
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(created["status"], "offered");
    let offer_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(
        created["offer"]["cleaned_names"],
        json!(["run.sh"]),
        "prompt and offer must expose only cleaned names"
    );
    assert!(
        !dir.path().join("received/run.sh").exists(),
        "nothing written before accept"
    );

    // 2. Accept the offer.
    let (st, accepted) = call_json(
        &app,
        "POST",
        &format!("/api/transfers/offers/{offer_id}/accept"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(accepted["state"], "sending");

    // 3. Stream first 10 bytes, verify resume offset is 10, pause/resume, then stream remaining bytes.
    let b64_part1 = base64::engine::general_purpose::STANDARD.encode(&payload[..10]);
    let (st, tr) = call_json(
        &app,
        "POST",
        &format!("/api/transfers/{offer_id}/chunks"),
        Some(json!({ "file": 0, "offset": 0, "data_base64": b64_part1 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tr["done"], 10);

    let (st, off) = call_json(
        &app,
        "GET",
        &format!("/api/transfers/{offer_id}/resume-offset/0"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(off["offset"], 10);

    // Pause blocks further chunks until resumed (FR-F4).
    let (st, _) = call_json(&app, "POST", &format!("/api/transfers/{offer_id}/pause"), None).await;
    assert_eq!(st, StatusCode::OK);
    let b64_part2 = base64::engine::general_purpose::STANDARD.encode(&payload[10..]);
    let (st, _) = call_json(
        &app,
        "POST",
        &format!("/api/transfers/{offer_id}/chunks"),
        Some(json!({ "file": 0, "offset": 10, "data_base64": b64_part2.clone() })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, _) = call_json(&app, "POST", &format!("/api/transfers/{offer_id}/resume"), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_json(
        &app,
        "POST",
        &format!("/api/transfers/{offer_id}/chunks"),
        Some(json!({
            "file": 0,
            "offset": 10,
            "data_base64": b64_part2,
            "sha256": hex_sha256(&payload[10..])
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 4. Complete transfer: file saved in `received/run.sh` with mode 0644 (exec bit stripped, FR-F9).
    let (st, done) = call_json(
        &app,
        "POST",
        &format!("/api/transfers/{offer_id}/complete"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(done["stored"][0]["name"], "run.sh");
    let saved_path = dir.path().join("received/run.sh");
    assert_eq!(std::fs::read(&saved_path).unwrap(), payload);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&saved_path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o644);
    }

    // 5. Receiving the same filename a second time never overwrites: saves as `run (1).sh` (FR-F8).
    let (_, created2) = offer_from(&app, peer, json!({
            "from": "BREW iPhone",
            "files": [{ "name": "run.sh", "size": 4 }]
        }))
    .await;
    let id2 = created2["id"].as_str().unwrap();
    call_json(&app, "POST", &format!("/api/transfers/offers/{id2}/accept"), None).await;
    call_json(
        &app,
        "POST",
        &format!("/api/transfers/{id2}/chunks"),
        Some(json!({
            "file": 0,
            "offset": 0,
            "data_base64": base64::engine::general_purpose::STANDARD.encode(b"data")
        })),
    )
    .await;
    let (st, done2) = call_json(&app, "POST", &format!("/api/transfers/{id2}/complete"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(done2["stored"][0]["name"], "run (1).sh");
    assert_eq!(std::fs::read(&saved_path).unwrap(), payload, "first file untouched");
    assert_eq!(std::fs::read(dir.path().join("received/run (1).sh")).unwrap(), b"data");

    // 6. Clearing history removes history entries without deleting received files on disk (FR-F8).
    let (_, snap_before) = call_json(&app, "GET", "/api/transfers", None).await;
    assert_eq!(snap_before["history"].as_array().unwrap().len(), 2);
    let (st, _) = call_json(&app, "DELETE", "/api/transfers/history", None).await;
    assert_eq!(st, StatusCode::OK);
    let (_, snap_after) = call_json(&app, "GET", "/api/transfers", None).await;
    assert!(snap_after["history"].as_array().unwrap().is_empty());
    assert!(saved_path.exists());
    assert!(dir.path().join("received/run (1).sh").exists());
}

#[tokio::test]
async fn fr_f4_f9_f10_limits_unregistered_peer_receive_off_and_cancel_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let devices = Devices::open(store).unwrap();
    let registered_peer = SecretKey::generate().peer_id();
    let stranger_peer = SecretKey::generate().peer_id();
    devices.add(registered_peer, "MacBook").unwrap();

    let mgr = TransferManager::new(dir.path(), Some(devices), None);
    let app = transfers::router(mgr);

    // 1. Default limit is 4 GiB; an offer above 4 GiB is refused with 413 Payload Too Large (FR-F10).
    let (_, snap) = call_json(&app, "GET", "/api/transfers", None).await;
    assert_eq!(snap["settings"]["max_bytes"], 4u64 * 1024 * 1024 * 1024);

    let (st, err) = offer_from(&app, registered_peer, json!({
            "from": "MacBook",
            "files": [
                { "name": "part1.bin", "size": 3u64 * 1024 * 1024 * 1024 },
                { "name": "part2.bin", "size": 2u64 * 1024 * 1024 * 1024 }
            ]
        }))
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(err["error"].as_str().unwrap().contains("TooLarge"));

    // 2. Unregistered peer is refused with 403 Forbidden (FR-F9, FR-F10).
    let (st, err) = offer_from(&app, stranger_peer, json!({
            "from": "Stranger",
            "files": [{ "name": "a.txt", "size": 5 }]
        }))
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(err["error"].as_str().unwrap().contains("NotRegistered"));

    // 3. Cancel removes partial files and records Cancelled in history (FR-F4).
    let (_, created) = offer_from(&app, registered_peer, json!({
            "from": "MacBook",
            "files": [{ "name": "big.bin", "size": 100 }]
        }))
    .await;
    let id = created["id"].as_str().unwrap();
    call_json(&app, "POST", &format!("/api/transfers/offers/{id}/accept"), None).await;
    call_json(
        &app,
        "POST",
        &format!("/api/transfers/{id}/chunks"),
        Some(json!({
            "file": 0,
            "offset": 0,
            "data_base64": base64::engine::general_purpose::STANDARD.encode([7u8; 40])
        })),
    )
    .await;
    assert!(dir.path().join(format!("received/.partial/{id}/0.part")).exists());
    let (st, cancelled) = call_json(&app, "POST", &format!("/api/transfers/{id}/cancel"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cancelled["result"], "cancelled");
    assert!(!dir.path().join(format!("received/.partial/{id}")).exists());

    // 4. Setting receive_mode to "off" refuses offers with 403 Forbidden (FR-F9).
    let (st, _) = call_json(
        &app,
        "PUT",
        "/api/transfers/settings",
        Some(json!({ "receive_mode": "off" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, err) = offer_from(&app, registered_peer, json!({
            "from": "MacBook",
            "files": [{ "name": "a.txt", "size": 5 }]
        }))
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert!(err["error"].as_str().unwrap().contains("ReceiveOff"));
}

#[tokio::test]
async fn fr_f9_auto_accept_skips_only_the_question() {
    let dir = tempfile::tempdir().unwrap();
    let devices = Devices::open(Arc::new(Store::open_in_memory().unwrap())).unwrap();
    let chosen = SecretKey::generate().peer_id();
    let other = SecretKey::generate().peer_id();
    let stranger = SecretKey::generate().peer_id();
    devices.add(chosen, "MacBook").unwrap();
    devices.add(other, "Phone").unwrap();
    let app = transfers::router(TransferManager::new(dir.path(), Some(devices), None));
    let settings = json!({
        "receive_mode": "auto_accept",
        "auto_accept_peers": [chosen.to_string(), stranger.to_string()],
        "max_bytes": 100,
    });
    let (st, _) = call_json(&app, "PUT", "/api/transfers/settings", Some(settings)).await;
    assert_eq!(st, StatusCode::OK);
    let offer = |name: &str, size: u64| json!({ "from": "Device", "files": [{ "name": name, "size": size }] });

    // The chosen device is accepted at once, under a cleaned name.
    let (st, v) = offer_from(&app, chosen, offer("../x.txt", 5)).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::CREATED, Some("accepted")), "{v}");
    let (_, snap) = call_json(&app, "GET", "/api/transfers", None).await;
    assert_eq!(snap["pending_offers"].as_array().unwrap().len(), 0);
    assert!(!snap["transfers"].to_string().contains(".."), "{snap}");

    // The size limit holds for it, and so does the registration check for a chosen stranger.
    let (st, _) = offer_from(&app, chosen, offer("big", 101)).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    let (st, _) = offer_from(&app, stranger, offer("a", 5)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Naming the chosen device in the body changes nothing: the sender is the connection's.
    let mut posing = offer("posing.txt", 5);
    posing["peer_id"] = json!(chosen.to_string());
    let (st, v) = offer_from(&app, other, posing.clone()).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::CREATED, Some("offered")), "{v}");
    assert_eq!(v["offer"]["peer_id"], other.to_string(), "{v}");
    let (st, v) = call_json(&app, "POST", "/api/transfers/offers", Some(posing)).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::CREATED, Some("offered")), "the local listener has no peer: {v}");

    // A registered device that was not chosen waits for an answer.
    let (st, v) = offer_from(&app, other, offer("b", 5)).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::CREATED, Some("offered")), "{v}");
}

/// FR-F9, #1656: a removed device's transfers and offers end with it, whether it was removed by hand
/// or on the hub. Another device's stay.
#[tokio::test]
async fn fr_f9_a_removed_device_loses_its_transfers_and_offers() {
    for on_the_hub in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let devices = Devices::open(Arc::new(Store::open_in_memory().unwrap())).unwrap();
        let (gone, stays) = (SecretKey::generate().peer_id(), SecretKey::generate().peer_id());
        if on_the_hub {
            devices.sync_from_hub(&[(gone, "old phone".into())]).unwrap();
        } else {
            devices.add(gone, "old phone").unwrap();
        }
        devices.add(stays, "laptop").unwrap();
        let app = transfers::router(TransferManager::new(dir.path(), Some(devices.clone()), None));
        let offer = |name: &str| json!({ "from": "phone", "files": [{ "name": name, "size": 4 }] });
        let mut ids = Vec::new();
        for (peer, name) in [(gone, "running.bin"), (gone, "checked.bin"), (gone, "waiting.bin"), (stays, "mine.bin"), (stays, "asked.bin")] {
            let (st, made) = offer_from(&app, peer, offer(name)).await;
            assert_eq!(st, StatusCode::CREATED);
            ids.push(made["id"].as_str().unwrap().to_owned());
        }
        for id in [&ids[0], &ids[1], &ids[3]] {
            assert_eq!(call_json(&app, "POST", &format!("/api/transfers/offers/{id}/accept"), None).await.0, StatusCode::OK);
            let chunk = json!({ "file": 0, "offset": 0, "data_base64": base64::engine::general_purpose::STANDARD.encode(b"ab") });
            assert_eq!(call_json(&app, "POST", &format!("/api/transfers/{id}/chunks"), Some(chunk)).await.0, StatusCode::OK);
        }
        // One of them failed: it came to its end too early.
        assert_ne!(call_json(&app, "POST", &format!("/api/transfers/{}/complete", ids[1]), None).await.0, StatusCode::OK);

        if on_the_hub {
            devices.sync_from_hub(&[]).unwrap();
        } else {
            devices.remove(&gone).unwrap();
        }

        let (_, now) = call_json(&app, "GET", "/api/transfers", None).await;
        let listed = |list: &str| -> Vec<String> { now[list].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap().to_owned()).collect() };
        assert_eq!(listed("transfers"), [ids[3].clone()], "hub: {on_the_hub}");
        assert_eq!(listed("pending_offers"), [ids[4].clone()]);
        let history = now["history"].as_array().unwrap();
        assert_eq!(history.len(), 3);
        for id in &ids[..3] {
            let row = history.iter().find(|r| r["id"] == *id).expect("in the history");
            assert_eq!((&row["result"], &row["reason"]), (&json!("cancelled"), &json!("device_removed")));
        }
        let partial: Vec<String> = std::fs::read_dir(dir.path().join("received/.partial")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(partial, [ids[3].clone()], "only the other device's partial files are left");

        let (st, _) = call_json(&app, "POST", &format!("/api/transfers/offers/{}/accept", ids[2]), None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "a withdrawn offer is not accepted");
        assert_eq!(offer_from(&app, gone, offer("again.bin")).await.0, StatusCode::FORBIDDEN);
    }
}
