//! FR-L31.14a (4) (#1483, the owner's choice B): an extension from a user market is downloaded by
//! the server and handed to the node, which installs it by its SHA-256. The market is a fake
//! `Probe` that answers by address, and the node a fake `WorkHandler` that records what it was
//! sent; the node's own side is tested in ember-node (`fr_w4_node_ose.rs`).

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use ember_network::work::client::WorkClient;
use ember_network::work::{
    input, output, refused, work, Done, Inputs, NodeDescription, OseExtensionInstall, OseExtensionResult, Output, Outputs,
    RefusalCode, Work, WorkHandler, MAX_FRAME,
};
use ember_server::api::ide_extensions;
use ember_server::api::ide_markets::{Markets, Probe};
use ember_server::api::market_vsix::{target_platform, VSIX_MAX};
use ember_server::computers::{default_connector, Computers, LocalComputer, Registry};
use ember_server::store::Store;
use futures::future::BoxFuture;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const BASE: &str = "https://gallery.example.com";
const FILE: &str = "https://gallery.example.com/api/acme/tool/1.2.0/file/acme.tool-1.2.0.vsix";
const ARM: &str = "https://gallery.example.com/api/acme/tool/darwin-arm64/1.2.0/file/acme.tool-1.2.0@darwin-arm64.vsix";
const CDN: &str = "https://cdn.example.net/acme.tool-1.2.0.vsix";

const QUERY: &str = "https://gallery.example.com/vscode/gallery/extensionquery";

type Answer = (u16, Option<String>, Vec<u8>);

/// A market that answers by address; an address it does not know is 404.
#[derive(Default)]
struct FakeMarket {
    answers: Mutex<HashMap<String, Answer>>,
    downloads: Mutex<Vec<String>>,
    /// The body of each gallery query.
    queries: Mutex<Vec<Value>>,
}

impl FakeMarket {
    fn set(&self, url: &str, status: u16, location: Option<&str>, body: Vec<u8>) {
        self.answers.lock().unwrap().insert(url.into(), (status, location.map(str::to_string), body));
    }

    fn answer(&self, url: &str) -> Answer {
        self.answers.lock().unwrap().get(url).cloned().unwrap_or((404, None, Vec::new()))
    }
}

#[async_trait::async_trait]
impl Probe for FakeMarket {
    async fn probe(&self, url: &str) -> anyhow::Result<Answer> {
        Ok(self.answer(url))
    }

    async fn download(&self, url: &str) -> anyhow::Result<Answer> {
        self.downloads.lock().unwrap().push(url.into());
        Ok(self.answer(url))
    }

    async fn query(&self, url: &str, body: Value) -> anyhow::Result<Answer> {
        self.queries.lock().unwrap().push(body);
        Ok(self.answer(url))
    }
}

/// What the node was sent: each stored VSIX (its named hash and its bytes) and each install.
#[derive(Default)]
struct Seen {
    vsix: Vec<(String, Vec<u8>)>,
    installs: Vec<OseExtensionInstall>,
}

#[derive(Clone)]
struct FakeNode {
    seen: Arc<Mutex<Seen>>,
    /// A node from before `OseVsixPut`: it refuses that kind.
    old: bool,
    os: &'static str,
    arch: &'static str,
}

impl WorkHandler for FakeNode {
    fn handle(&self, work: Work, mut inputs: Inputs, mut outputs: Outputs) -> BoxFuture<'static, ()> {
        let node = self.clone();
        Box::pin(async move {
            let out = |kind| Output { kind: Some(kind) };
            let answer = match work.kind {
                Some(work::Kind::Describe(_)) => out(output::Kind::Description(NodeDescription {
                    versions: vec!["ember.work.v1".into()],
                    os: node.os.into(),
                    arch: node.arch.into(),
                    ose_version: Some("1.139.1".into()),
                    ..Default::default()
                })),
                Some(work::Kind::OseVsixPut(put)) if !node.old => {
                    let mut data = Vec::new();
                    while (data.len() as u64) < put.size {
                        match inputs.recv().await {
                            Some(Ok(i)) => match i.kind {
                                Some(input::Kind::FileChunk(c)) => data.extend_from_slice(&c.data),
                                other => panic!("not a file chunk: {other:?}"),
                            },
                            other => panic!("the bytes ended early: {other:?}"),
                        }
                    }
                    node.seen.lock().unwrap().vsix.push((put.sha256, data));
                    out(output::Kind::Done(Done {}))
                }
                Some(work::Kind::OseExtensionInstall(install)) => {
                    node.seen.lock().unwrap().installs.push(install);
                    out(output::Kind::OseExtension(OseExtensionResult { status: 200, body: br#"{"installed":true}"#.to_vec() }))
                }
                _ => refused(RefusalCode::UnknownKind, "this node does not know that kind of work"),
            };
            let _ = outputs.send(&answer).await;
        })
    }
}

struct Local(FakeNode);

impl LocalComputer for Local {
    fn work(&self) -> WorkClient {
        WorkClient::in_process(Arc::new(self.0.clone()))
    }

    fn allow_folder(&self, _folder: &std::path::Path) -> bool {
        true
    }
}

struct Fx {
    app: Router,
    market: Arc<FakeMarket>,
    seen: Arc<Mutex<Seen>>,
    /// The added market's id.
    id: String,
    /// The database file, for an entry written by other means.
    db: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

async fn fx(node: impl FnOnce(&mut FakeNode)) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let store = Arc::new(Store::open(&db).unwrap());
    let market = Arc::new(FakeMarket::default());
    market.set(&format!("{BASE}/api/-/search?size=1"), 200, None, br#"{"offset":0,"totalSize":0,"extensions":[]}"#.to_vec());
    let markets = Arc::new(Markets::new(store.clone(), market.clone()));
    let id = markets.add("Team", BASE, "owner").await.unwrap().id;
    let seen = Arc::new(Mutex::new(Seen::default()));
    let mut n = FakeNode { seen: seen.clone(), old: false, os: "macos", arch: "aarch64" };
    node(&mut n);
    let computers = Computers::new(Registry::new(store), default_connector());
    computers.set_local_start(Arc::new(move |_calls| Ok(Arc::new(Local(n.clone())) as Arc<dyn LocalComputer>)));
    let app = ide_extensions::router(computers, markets);
    Fx { app, market, seen, id, db, _dir: dir }
}

impl Fx {
    async fn install(&self, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri("/api/computers/local/ide/extensions")
            .body(Body::from(body.to_string()))
            .unwrap();
        let r = self.app.clone().oneshot(req).await.unwrap();
        let status = r.status();
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// The record of `acme.tool` 1.2.0 with these files.
    fn record(&self, downloads: Value) {
        let v = json!({ "namespace": "acme", "name": "tool", "version": "1.2.0", "targetPlatform": "universal",
            "files": { "download": FILE }, "downloads": downloads });
        self.market.set(&format!("{BASE}/api/acme/tool"), 200, None, v.to_string().into_bytes());
        self.market.set(&format!("{BASE}/api/acme/tool/1.2.0"), 200, None, v.to_string().into_bytes());
    }

    /// The record of `acme.tool` at `version`, and as the market's newest when `newest`.
    fn version(&self, version: &str, engine: &str, pre: bool, newest: bool) {
        let file = format!("{BASE}/file/{version}.vsix");
        let v = json!({ "namespace": "acme", "name": "tool", "version": version, "engines": { "vscode": engine },
            "preRelease": pre, "downloads": { "universal": file } });
        self.market.set(&format!("{BASE}/api/acme/tool/{version}"), 200, None, v.to_string().into_bytes());
        if newest {
            self.market.set(&format!("{BASE}/api/acme/tool"), 200, None, v.to_string().into_bytes());
        }
        self.market.set(&file, 200, None, vsix("acme", "tool", version, 10));
    }

    /// The gallery's versions of `acme.tool`: (version, platform, engine, pre-release).
    fn gallery(&self, versions: &[(&str, &str, &str, bool)]) {
        let versions: Vec<Value> = versions
            .iter()
            .map(|(version, platform, engine, pre)| {
                let mut properties = vec![json!({ "key": "Microsoft.VisualStudio.Code.Engine", "value": engine })];
                if *pre {
                    properties.push(json!({ "key": "Microsoft.VisualStudio.Code.PreRelease", "value": "true" }));
                }
                json!({ "version": version, "targetPlatform": platform, "properties": properties })
            })
            .collect();
        let body = json!({ "results": [{ "extensions": [{ "extensionName": "tool", "versions": versions }] }] });
        self.market.set(QUERY, 200, None, body.to_string().into_bytes());
    }

    fn installed(&self) -> Vec<String> {
        self.seen.lock().unwrap().installs.iter().map(|i| i.version.clone().unwrap_or_default()).collect()
    }

    /// Asserts that the node was sent nothing at all.
    fn nothing_sent(&self) {
        let seen = self.seen.lock().unwrap();
        assert!(seen.vsix.is_empty() && seen.installs.is_empty(), "{:?}", seen.installs);
    }
}

fn hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// A VSIX as vsce writes it (deflated entries), with `pad` bytes that do not compress.
fn vsix(publisher: &str, name: &str, version: &str, pad: usize) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let deflated = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    z.start_file("extension/package.json", deflated).unwrap();
    z.write_all(json!({ "publisher": publisher, "name": name, "version": version }).to_string().as_bytes()).unwrap();
    z.start_file("extension/data.bin", deflated).unwrap();
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let noise: Vec<u8> = std::iter::repeat_with(|| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as u8
    })
    .take(pad)
    .collect();
    z.write_all(&noise).unwrap();
    z.finish().unwrap().into_inner()
}

#[test]
fn fr_l31_14a_the_node_os_and_arch_name_the_vs_code_platform() {
    for (os, arch, want) in [
        ("macos", "aarch64", Some("darwin-arm64")),
        ("macos", "x86_64", Some("darwin-x64")),
        ("linux", "x86_64", Some("linux-x64")),
        ("linux", "aarch64", Some("linux-arm64")),
        ("linux", "arm", Some("linux-armhf")),
        ("windows", "x86_64", Some("win32-x64")),
        ("windows", "aarch64", Some("win32-arm64")),
        ("", "", None),
        ("freebsd", "x86_64", None),
    ] {
        assert_eq!(target_platform(os, arch), want, "{os} {arch}");
    }
}

/// The node gets the market's bytes, larger than one work frame, for its own platform, through the
/// redirect Open VSX itself uses, and is asked to install that hash.
#[tokio::test]
async fn fr_l31_14a_an_install_from_a_user_market_hands_the_file_to_the_node() {
    let f = fx(|_| {}).await;
    f.record(json!({ "universal": FILE, "darwin-arm64": ARM }));
    let data = vsix("Acme", "tool", "1.2.0", 2 * MAX_FRAME);
    assert!(data.len() > MAX_FRAME);
    f.market.set(ARM, 302, Some(CDN), Vec::new());
    f.market.set(CDN, 200, None, data.clone());

    let (status, body) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(f.market.downloads.lock().unwrap().as_slice(), [ARM, CDN]);
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.vsix.len(), 1);
    assert_eq!(seen.vsix[0].0, hex(&data));
    assert!(seen.vsix[0].1 == data, "the node has the market's bytes");
    let i = &seen.installs[0];
    assert_eq!((i.id.as_str(), i.version.as_deref(), i.vsix.as_deref()), ("acme.tool", Some("1.2.0"), Some(hex(&data).as_str())));
}

#[tokio::test]
async fn fr_l31_14a_a_computer_with_no_file_of_its_own_gets_the_universal_one_or_a_reason() {
    let f = fx(|n| (n.os, n.arch) = ("linux", "x86_64")).await;
    f.record(json!({ "universal": FILE, "darwin-arm64": ARM }));
    f.market.set(FILE, 200, None, vsix("acme", "tool", "1.2.0", 10));
    let (status, body) = f.install(json!({ "id": "acme.tool", "version": "1.2.0", "market": f.id })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(f.market.downloads.lock().unwrap().as_slice(), [FILE]);

    // A gallery that lists no files by platform names one file.
    let f = fx(|_| {}).await;
    f.record(Value::Null);
    f.market.set(FILE, 200, None, vsix("acme", "tool", "1.2.0", 10));
    let (status, body) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let f = fx(|n| (n.os, n.arch) = ("linux", "x86_64")).await;
    f.record(json!({ "darwin-arm64": ARM }));
    let (status, body) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body["error"].as_str().unwrap().contains("linux-x64"), "{body}");
    f.nothing_sent();
}

/// A market cannot answer with another extension, another version, or something that is no VSIX.
#[tokio::test]
async fn fr_l31_14a_a_file_that_is_not_the_asked_extension_never_reaches_the_node() {
    for (what, data) in [
        ("another publisher", vsix("evil", "tool", "1.2.0", 10)),
        ("another name", vsix("acme", "other", "1.2.0", 10)),
        ("another version", vsix("acme", "tool", "9.9.9", 10)),
        ("no VSIX", b"<html>".to_vec()),
    ] {
        let f = fx(|_| {}).await;
        f.record(json!({ "universal": FILE }));
        f.market.set(FILE, 200, None, data);
        let (status, body) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{what}: {body}");
        f.nothing_sent();
    }
}

#[tokio::test]
async fn fr_l31_14a_a_download_stays_on_https_off_the_marketplace_and_within_its_limits() {
    // A redirect to the Marketplace names the reason; its host is never asked.
    let f = fx(|_| {}).await;
    f.record(json!({ "universal": FILE }));
    f.market.set(FILE, 302, Some("https://acme.gallery.vsassets.io/x.vsix"), Vec::new());
    let (status, body) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap().contains("Microsoft"), "{body}");
    assert_eq!(f.market.downloads.lock().unwrap().len(), 1);
    f.nothing_sent();

    // So does a record whose file is there.
    let f = fx(|_| {}).await;
    f.record(json!({ "universal": "https://marketplace.visualstudio.com/x.vsix" }));
    let (status, _) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(f.market.downloads.lock().unwrap().is_empty());

    // Plain http, and a redirect loop.
    for to in ["http://cdn.example.net/x.vsix", FILE] {
        let f = fx(|_| {}).await;
        f.record(json!({ "universal": FILE }));
        f.market.set(FILE, 302, Some(to), Vec::new());
        let (status, body) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{to}: {body}");
        assert!(f.market.downloads.lock().unwrap().len() <= 4, "{to}");
        f.nothing_sent();
    }

    // Over the manager's limit.
    let f = fx(|_| {}).await;
    f.record(json!({ "universal": FILE }));
    f.market.set(FILE, 200, None, vec![0; VSIX_MAX + 1]);
    let (status, _) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    f.nothing_sent();
}

/// An old node refuses the file: the install stops, and the same id is never installed from Open
/// VSX instead.
#[tokio::test]
async fn fr_l31_14a_a_node_too_old_for_the_file_is_never_asked_to_install_the_id() {
    let f = fx(|n| n.old = true).await;
    f.record(json!({ "universal": FILE }));
    f.market.set(FILE, 200, None, vsix("acme", "tool", "1.2.0", 10));
    let (status, body) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap().contains("ember-node"), "{body}");
    f.nothing_sent();
}

#[tokio::test]
async fn fr_l31_14a_an_install_names_a_market_by_id_and_open_vsx_stays_as_it_was() {
    let f = fx(|_| {}).await;
    let (status, _) = f.install(json!({ "id": "acme.tool", "market": "nope" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = f.install(json!({ "id": "acme.tool", "url": BASE })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = f.install(json!({ "id": "../../etc", "market": f.id })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute("INSERT INTO ide_markets (id, name, url, added_by, added_at) VALUES ('ms', 'Planted', 'https://marketplace.visualstudio.com', 'x', 0)", [])
        .unwrap();
    let (status, _) = f.install(json!({ "id": "acme.tool", "market": "ms" })).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    f.nothing_sent();

    // Open VSX, named or not: the OSE downloads it, so the server does not.
    for body in [json!({ "id": "acme.tool" }), json!({ "id": "acme.tool", "market": "openvsx" })] {
        let (status, _) = f.install(body).await;
        assert_eq!(status, StatusCode::OK);
    }
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.installs.len(), 2);
    assert!(seen.vsix.is_empty() && seen.installs.iter().all(|i| i.vsix.is_none()));
    assert!(f.market.downloads.lock().unwrap().is_empty());
}

/// Open VSX's newest version may be a pre-release for a newer editor (rust-analyzer, 2026-12-23):
/// the server installs the version the OSE would have chosen.
#[tokio::test]
async fn fr_l31_14a_the_newest_stable_version_the_editor_can_run_is_installed() {
    let f = fx(|_| {}).await;
    f.version("0.4.9", "^1.144.0", true, true);
    f.version("0.3.7", "^1.93.0", false, false);
    f.gallery(&[
        ("0.4.9", "universal", "^1.144.0", true),
        ("0.4.8", "universal", "^1.93.0", true),
        ("0.3.9", "darwin-arm64", "^1.144.0", false),
        ("0.3.8", "linux-x64", "^1.93.0", false),
        ("0.3.7", "darwin-arm64", "^1.93.0", false),
        ("0.3.6", "darwin-arm64", "^1.93.0", false),
    ]);
    let (status, body) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(f.installed(), ["0.3.7"]);
    let queries = f.market.queries.lock().unwrap().clone();
    assert_eq!(queries.len(), 1);
    assert!(queries[0].to_string().contains("acme.tool"), "{}", queries[0]);

    // A stable version that needs a newer editor is passed over too.
    let f = fx(|_| {}).await;
    f.version("2.0.0", "^1.144.0", false, true);
    f.version("1.9.0", "^1.139.0", false, false);
    f.gallery(&[("2.0.0", "universal", "^1.144.0", false), ("1.9.0", "universal", "^1.139.0", false)]);
    f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(f.installed(), ["1.9.0"]);

    // A newest version that fits needs no gallery query.
    let f = fx(|_| {}).await;
    f.version("2.0.0", "^1.139.0", false, true);
    f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(f.installed(), ["2.0.0"]);
    assert!(f.market.queries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fr_l31_14a_with_no_stable_version_that_fits_a_fitting_pre_release_or_a_reason() {
    let f = fx(|_| {}).await;
    f.version("0.2.0", "^1.144.0", true, true);
    f.version("0.1.0", "^1.93.0", true, false);
    f.gallery(&[("0.2.0", "universal", "^1.144.0", true), ("0.1.0", "universal", "^1.93.0", true)]);
    f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(f.installed(), ["0.1.0"]);

    let f = fx(|_| {}).await;
    f.version("0.2.0", "^1.144.0", false, true);
    f.gallery(&[("0.2.0", "universal", "^1.144.0", false)]);
    let (status, body) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body["error"].as_str().unwrap().contains("1.139.1"), "{body}");
    f.nothing_sent();

    // A market whose gallery does not answer is a market failure, not a guess.
    let f = fx(|_| {}).await;
    f.version("0.2.0", "^1.144.0", false, true);
    let (status, body) = f.install(json!({ "id": "acme.tool", "market": f.id })).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    f.nothing_sent();
}

#[test]
fn fr_l31_14a_an_engine_range_is_read_as_vs_code_reads_it() {
    use ember_server::api::market_vsix::engine_fits;
    for (range, fits) in [
        ("*", true),
        ("^1.93.0", true),
        ("^1.139.0", true),
        ("^1.139.1", true),
        ("^1.139.2", false),
        ("^1.144.0", false),
        ("^1.139.0-20260101", true),
        (">=1.100.0", true),
        ("1.139.x", true),
        ("1.139.1", true),
        ("1.93.0", false),
        ("^0.10.0", false),
        ("not a range", false),
        ("", false),
    ] {
        assert_eq!(engine_fits(range, "1.139.1"), fits, "{range:?}");
    }
}
