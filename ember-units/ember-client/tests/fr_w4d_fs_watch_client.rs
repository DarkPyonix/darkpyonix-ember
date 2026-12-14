//! FR-W4d (#460): `Api::watch_fs` against the real `ember-server` binary, which relays to its
//! composed local node (computer `local`), with the app reaching the server over plain HTTP and
//! over the transport (loopback letify). The watched folder lives under the server's `HOME`, the
//! local node's root. Event timing varies, so waits poll with a bound.

use std::time::Duration;

use ember_client::core::api::Api;
use ember_client::core::fs_watch::{FsChangeKind, FsWatch, FsWatchMessage};
use ember_network::transport::{BackendKind, Dialer, LetifyConfig, SecretKey, Transport, TransportConfig};

#[path = "server_bin/mod.rs"]
mod server_bin;

const BOUND: Duration = Duration::from_secs(20);

struct Fx {
    server: server_bin::Server,
    cid: String,
    root: std::path::PathBuf,
}

async fn fx(opts: server_bin::Options) -> Option<Fx> {
    let server = server_bin::start(opts).await?;
    let root = server.home().join("root");
    std::fs::create_dir_all(&root).unwrap();
    Some(Fx { server, cid: "local".into(), root })
}

async fn next_until(w: &mut FsWatch, what: &str, want: impl Fn(&FsWatchMessage) -> bool) -> FsWatchMessage {
    let deadline = tokio::time::Instant::now() + BOUND;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, w.next()).await {
            Ok(Ok(Some(m))) if want(&m) => return m,
            Ok(Ok(Some(_))) => continue,
            other => panic!("no {what} within {BOUND:?}: {other:?}"),
        }
    }
}

/// Watch the root, write a file, see it, unwatch.
async fn exercise(api: &Api, f: &Fx) {
    let mut w = api.watch_fs(&f.cid).await.expect("the watch socket opens");
    let id = w.watch(&f.root, true).await.unwrap();
    let ok = next_until(&mut w, "watching", |m| !matches!(m, FsWatchMessage::Change { .. })).await;
    assert_eq!(ok, FsWatchMessage::Watching { id, path: f.root.clone() });
    let a = f.root.join("a.txt");
    std::fs::write(&a, "x").unwrap();
    next_until(&mut w, "the change", |m| match m {
        FsWatchMessage::Change { id: got, events } => {
            *got == id && events.iter().any(|e| e.path == a && matches!(e.kind, FsChangeKind::Created | FsChangeKind::Changed))
        }
        _ => false,
    })
    .await;
    w.unwatch(id).await.unwrap();
    next_until(&mut w, "unwatched", |m| *m == FsWatchMessage::Unwatched { id }).await;
    w.close().await;
}

#[tokio::test]
async fn fr_w4d_client_watches_over_http() {
    let Some(f) = fx(server_bin::Options::default()).await else { return };
    let api = Api::with_token(&f.server.url, Some(f.server.token.clone())).unwrap();
    exercise(&api, &f).await;
    // An unknown computer keeps the server's 404.
    let err = api.watch_fs("nope").await.err().expect("refused");
    assert!(matches!(err, ember_client::core::api::ApiError::Status { status: 404, .. }), "{err:?}");
}

#[tokio::test]
async fn fr_w4d_client_watches_over_the_transport() {
    let Some(f) = fx(server_bin::Options { transport: true, ..Default::default() }).await else { return };
    let letify = LetifyConfig { connect_timeout: Duration::from_secs(5), ..LetifyConfig::default() };
    let device = Transport::bind(
        TransportConfig::new(SecretKey::generate()).backend(BackendKind::Letify).letify(letify).bind_addr("127.0.0.1:0".parse().unwrap()),
    )
    .await
    .unwrap();
    let r = f
        .server
        .request(reqwest::Method::POST, "/api/devices")
        .json(&serde_json::json!({ "peer_id": device.peer_id().to_string(), "name": "phone" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "{}", r.text().await.unwrap_or_default());
    let api = Api::over_transport(Dialer::new(device), f.server.transport_peer().await);
    exercise(&api, &f).await;
}
