//! The transfer client sending to a computer other than the server (SPEC `FR-F14`, `FR-F13`,
//! #773): the real `ember-server` binary relaying to a real `ember-node` binary over the
//! transport.

use std::time::Duration;

use ember_client::core::api::Api;
use ember_client::core::transfers::{offer_to, prepare, sha256_hex, upload_to, TransferTarget, UploadEnd, UploadOptions};

#[path = "server_bin/mod.rs"]
mod server_bin;

#[tokio::test]
async fn fr_f14_upload_to_a_computer_stores_the_file_on_its_node() {
    // The server's own computer receives on `/api/transfers`, so the target is a second node:
    // the real `ember-node` binary, enrolled by its peer id and admitting only this server.
    let Some(server) = server_bin::start(server_bin::Options { transport: true, ..Default::default() }).await else { return };
    let Some(node) = server_bin::start_node(server.transport_peer().await.peer).await else { return };
    let pi = server.register_computer("pi", &node).await;
    let state = node.state_dir.clone();
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let api = Api::with_token(&server.url, Some(server.token.clone())).unwrap();

    let data: Vec<u8> = (0..700_000u32).map(|i| (i % 253) as u8).collect();
    let src = base.join("photo.jpg");
    tokio::fs::write(&src, &data).await.unwrap();
    let files = prepare(&[src]).await.unwrap();

    let target = TransferTarget::Computer(pi);
    let created = offer_to(&api, &target, "MacBook", None, &files).await.unwrap();
    assert_eq!(created.status, "accepted");
    let opts = UploadOptions {
        chunk_bytes: 256 * 1024,
        poll: Duration::from_millis(20),
        answer_timeout: Duration::from_secs(10),
        max_retries: 10,
        retry_delay: Duration::from_millis(40),
    };
    let end = tokio::time::timeout(Duration::from_secs(30), upload_to(&api, &target, &created.id, &files, &opts, &mut |_| {}))
        .await
        .unwrap()
        .unwrap();
    match end {
        UploadEnd::Done(stored) => assert_eq!(stored[0].sha256, sha256_hex(&data)),
        other => panic!("unexpected end {other:?}"),
    }
    assert_eq!(std::fs::read(state.join("received/photo.jpg")).unwrap(), data);
}
