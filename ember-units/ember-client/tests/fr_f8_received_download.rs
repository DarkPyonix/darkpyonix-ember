//! FR-F8 (#1221): the app downloads a received file from the receiving computer into its cache,
//! against the real ember-server binary (its `received` folder under the data dir), over plain
//! HTTP and over the transport (loopback letify).

use std::path::Path;

use ember_client::core::api::{received_part_path, Api};
use ember_client::core::transfers::ReceivedFileError;
use ember_network::transport::Dialer;

#[path = "server_bin/mod.rs"]
mod server_bin;

fn put(data: &Path, name: &str, bytes: &[u8]) {
    let path = data.join("received").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// The server binary, and an `Api` for it over plain HTTP.
async fn over_http(opts: server_bin::Options) -> Option<(server_bin::Server, Api)> {
    let server = server_bin::start(opts).await?;
    let api = Api::with_token(&server.url, Some(server.token.clone())).unwrap();
    Some((server, api))
}

async fn serve_http(app: axum::Router) -> Api {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Api::with_token(&url, None).unwrap()
}

#[tokio::test]
async fn received_download_over_http_lands_in_the_cache_with_progress() {
    let _data = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..300_001u32).map(|i| (i % 253) as u8).collect();
    let Some((server, api)) = over_http(server_bin::Options::default()).await else { return };
    let data = &server.data_dir;
    put(data, "photos/a b.png", &bytes);

    let dest = cache.path().join("ember/received/srv/photos/a b.png");
    let mut seen = Vec::new();
    let n = api.download_received_file("photos/a b.png", &dest, |done, total| seen.push((done, total))).await.unwrap();
    assert_eq!(n, bytes.len() as u64);
    assert!(std::fs::read(&dest).unwrap() == bytes, "the cached copy equals the received file");
    assert!(!received_part_path(&dest).exists(), "no part file is left");
    assert_eq!(seen.first(), Some(&(0, Some(bytes.len() as u64))));
    assert_eq!(seen.last(), Some(&(bytes.len() as u64, Some(bytes.len() as u64))));
    assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "progress only grows");

    // A second download replaces the cached copy.
    put(data, "photos/a b.png", b"newer");
    api.download_received_file("photos/a b.png", &dest, |_, _| {}).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"newer");
}

#[tokio::test]
async fn received_download_over_the_transport() {
    let cache = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..200_003u32).map(|i| (i % 7) as u8).collect();
    let Some(server) = server_bin::start(server_bin::transport_options()).await else { return };
    put(&server.data_dir, "notes.pdf", &bytes);
    let device = server_bin::letify_device().await;
    server.add_device(&device.peer_id(), "phone").await;
    let api = Api::over_transport(Dialer::new(device), server.transport_peer().await);

    let dest = cache.path().join("notes.pdf");
    let n = api.download_received_file("notes.pdf", &dest, |_, _| {}).await.unwrap();
    assert_eq!(n, bytes.len() as u64);
    assert!(std::fs::read(&dest).unwrap() == bytes);
}

#[tokio::test]
async fn received_download_failures_are_typed_and_leave_nothing() {
    let cache = tempfile::tempdir().unwrap();
    let Some((server, api)) = over_http(server_bin::Options::default()).await else { return };
    let data = &server.data_dir;
    std::fs::write(data.join("secret.txt"), b"data dir secret").unwrap();
    put(data, ".partial/tr-1/0.part", b"partial");
    let dest = cache.path().join("x");

    for (name, want) in [
        ("gone.txt", ReceivedFileError::Missing),
        ("../secret.txt", ReceivedFileError::Refused),
        (".partial/tr-1/0.part", ReceivedFileError::Refused),
    ] {
        let got = api.download_received_file(name, &dest, |_, _| {}).await;
        assert_eq!(got, Err(want), "{name}");
        assert!(!dest.exists(), "{name}: nothing is cached");
        assert!(!received_part_path(&dest).exists(), "{name}: no part file is left");
    }

    // A server without the route (older than #1221).
    let old = serve_http(axum::Router::new()).await;
    assert_eq!(old.download_received_file("a.txt", &dest, |_, _| {}).await, Err(ReceivedFileError::Unsupported));

    // A server that is not there.
    let none = Api::with_token("http://127.0.0.1:1", None).unwrap();
    assert_eq!(none.download_received_file("a.txt", &dest, |_, _| {}).await, Err(ReceivedFileError::Unreachable));
    assert!(!dest.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn received_download_cache_not_writable_is_a_disk_error() {
    let Some((server, api)) = over_http(server_bin::Options::default()).await else { return };
    put(&server.data_dir, "a.txt", b"a");
    let cache = tempfile::tempdir().unwrap();
    // A file where the cache folder should be.
    std::fs::write(cache.path().join("blocked"), b"").unwrap();
    let dest = cache.path().join("blocked/a.txt");
    assert_eq!(api.download_received_file("a.txt", &dest, |_, _| {}).await, Err(ReceivedFileError::Disk));
}
