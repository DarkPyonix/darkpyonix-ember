//! FR-S21: web screens, against a real `ember_node` on the in-memory transport (FR-X9h), the
//! server's routes behind the auth layer (FR-S9, FR-S10, FR-S11) and the real `ember-a2a mcp`
//! binary for the `web_screen_show` tool.
//!
//! The session's working folder is `<root>/work` on the node `box`; `<root>/secret` is inside the
//! node's root but outside that folder, so only the server's check keeps it out.

#[path = "mem_node/mod.rs"]
mod mem_node;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_server::a2a::{A2a, A2aConfig, A2aStore};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::api::{tools, web};
use ember_server::auth::{self, ServerAuth};
use ember_server::computers::Registry;
use ember_server::mcp::McpRegistry;
use ember_server::session::{NewSession, Sessions};
use ember_server::store::Store;
use http_body_util::BodyExt;
use mem_node::{MemNet, MemNode};
use serde_json::{json, Value};
use tower::ServiceExt;

const NODE_TOKEN: &str = "node-token";
const HOST: &str = "127.0.0.1:8740";

struct World {
    guarded: Router,
    url: String,
    token: String,
    a2a: Arc<A2a>,
    store: Arc<Store>,
    computer: String,
    session: String,
    root: PathBuf,
    /// Kept so the node and its transport live as long as the world.
    _node: MemNode,
    _mem: MemNet,
    _dir: tempfile::TempDir,
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let tools = web::native::Tools::in_folders(vec![dir.path().join("tools")]);
    world_with(dir, tools).await
}

/// A world whose native builds (FR-L41.5) use `tools`.
async fn world_with(dir: tempfile::TempDir, tools: web::native::Tools) -> World {
    let root = dir.path().join("node").canonicalize_or_create();
    write(&root.join("work/page/index.html"), "<h1>dashboard</h1>");
    write(&root.join("work/page/assets/app.js"), "console.log('app')");
    write(&root.join("work/single.html"), "<p>single</p>");
    write(&root.join("work/notes.txt"), "not a page");
    write(&root.join("secret/secret.html"), "<p>secret</p>");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("secret"), root.join("work/escape")).unwrap();
        std::os::unix::fs::symlink(root.join("secret/secret.html"), root.join("work/page/leak.html")).unwrap();
    }

    let mem = MemNet::new();
    let node = mem.serve(Node::new(NodeConfig::new(NODE_TOKEN, vec![root.clone()])).unwrap());
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let computers = mem.computers(Registry::new(store.clone()));
    let computer = computers.register("box", &node.addr).unwrap().id;
    let a2a = A2a::new(sessions.clone(), A2aStore::open_in_memory().unwrap(), A2aConfig::new("http://127.0.0.1:1"));
    a2a.install();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mcp = McpRegistry::open(store.clone(), &data).unwrap();
    let native = web::native::Builds::new(data.join("web-native"), tools);
    let app = web::router(sessions.clone(), computers.clone(), a2a.clone(), native).merge(tools::router(store.clone(), mcp));
    let token = auth::load_or_create_token(&data).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let guarded = auth::protect(app, ServerAuth::new(token.clone(), addr, []));
    let served = guarded.clone();
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });

    let session = sessions
        .create(NewSession {
            project: "core".into(),
            agent: AgentKind::Scripted,
            cwd: root.join("work"),
            model: None,
            title: "maker".into(),
            chat_mode: ember_server::store::ChatMode::Agent,
        })
        .unwrap()
        .id;
    computers.registry().set_session_computer(&session, &computer, None, None).unwrap();
    World { guarded, url: format!("http://{addr}"), token, a2a, store, computer, session, root, _node: node, _mem: mem, _dir: dir }
}

trait CanonicalOrCreate {
    fn canonicalize_or_create(&self) -> PathBuf;
}

impl CanonicalOrCreate for PathBuf {
    fn canonicalize_or_create(&self) -> PathBuf {
        std::fs::create_dir_all(self).unwrap();
        self.canonicalize().unwrap()
    }
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn content_type(&self) -> String {
        self.headers.get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string()
    }
}

impl World {
    /// One request through the auth layer; `bearer` is sent as `Authorization: Bearer`.
    async fn send(&self, method: &str, uri: &str, bearer: Option<&str>, extra: &[(&str, &str)], body: Option<Value>) -> Answer {
        let mut req = Request::builder().method(method).uri(uri).header("host", HOST);
        if let Some(t) = bearer {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        let body = match body {
            Some(b) => {
                req = req.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let res = self.guarded.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        Answer { status, headers, body }
    }

    /// A call with the server token (FR-S11).
    async fn owner(&self, method: &str, uri: &str, body: Option<Value>) -> Answer {
        self.send(method, uri, Some(&self.token), &[], body).await
    }

    /// `web_screen_show` as the session's agent: the agent route with its runtime token.
    async fn show(&self, path: &str, title: &str) -> Answer {
        let runtime = self.a2a.store().issue_token(&self.session).unwrap();
        self.send("POST", "/api/a2a/web-screens", Some(&runtime), &[], Some(json!({ "path": path, "title": title })))
            .await
    }

    async fn screens(&self) -> Vec<Value> {
        let a = self.owner("GET", "/api/web", None).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text());
        a.json().as_array().unwrap().clone()
    }

    fn web_cards(&self) -> Vec<Value> {
        self.store
            .events_after(&self.session, 0)
            .unwrap()
            .into_iter()
            .map(|e| serde_json::to_value(&e.event).unwrap())
            .filter(|e| e["kind"] == "web_screen")
            .collect()
    }
}

/// Runs the real `ember-a2a mcp` with the session's runtime token: initialize, then one
/// `tools/call` of `web_screen_show`. Returns the call's answer frame.
fn call_mcp_tool(url: &str, runtime: &str, arguments: Value) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ember-a2a"))
        .arg("mcp")
        .env("EMBER_URL", url)
        .env("EMBER_RUNTIME_TOKEN", runtime)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        stdout.read_to_string(&mut s).unwrap();
        s
    });
    for frame in [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-11-25" } }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "web_screen_show", "arguments": arguments } }),
    ] {
        writeln!(stdin, "{frame}").unwrap();
    }
    drop(stdin);
    let out = reader.join().unwrap();
    assert!(child.wait().unwrap().success());
    let frames: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let tools: Vec<&str> =
        frames[1]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(tools, ["channel_post", "web_screen_show"]);
    frames[2].clone()
}

async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), f).await.expect("timed out")
}

// ---- (1) web_screen_show -------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_s21_web_screen_show_stores_a_screen_and_posts_the_web_card() {
    within(async {
        let w = world().await;
        let runtime = w.a2a.store().issue_token(&w.session).unwrap();
        let (url, args) = (w.url.clone(), json!({ "path": "page", "title": "Dashboard" }));
        let frame = tokio::task::spawn_blocking(move || call_mcp_tool(&url, &runtime, args)).await.unwrap();
        assert!(frame["result"]["isError"].is_null(), "{frame}");
        let text = frame["result"]["content"][0]["text"].as_str().unwrap().to_string();

        let screens = w.screens().await;
        assert_eq!(screens.len(), 1, "{screens:?}");
        let s = &screens[0];
        let id = s["id"].as_str().unwrap();
        assert!(text.contains(id), "{text}");
        assert_eq!(s["title"], "Dashboard");
        assert_eq!(s["session"], w.session.as_str());
        assert!(s["created_at"].as_i64().unwrap() > 0);
        assert_eq!(
            s["source"],
            json!({
                "kind": "files",
                "computer": w.computer,
                "root": w.root.join("work/page").to_str().unwrap(),
                "entry": "index.html",
            })
        );
        assert_eq!(w.owner("GET", &format!("/api/web/{id}"), None).await.json(), *s);
        assert_eq!(w.web_cards(), vec![json!({ "kind": "web_screen", "screen": id, "title": "Dashboard" })]);

        // A single `.html` file: its folder is the root, the file the entry.
        let a = w.show("single.html", "Single").await;
        assert_eq!(a.status, StatusCode::CREATED, "{}", a.text());
        let single = a.json();
        assert_eq!(single["source"]["root"], w.root.join("work").to_str().unwrap());
        assert_eq!(single["source"]["entry"], "single.html");
        assert_eq!(w.web_cards().len(), 2);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_s21_web_screen_show_refuses_a_path_outside_the_working_folder_and_stores_nothing() {
    within(async {
        let w = world().await;
        let secret = w.root.join("secret/secret.html");
        let mut refused: Vec<(String, StatusCode, &str)> = vec![
            ("../secret/secret.html".into(), StatusCode::FORBIDDEN, "outside_working_folder"),
            ("page/../../secret/secret.html".into(), StatusCode::FORBIDDEN, "outside_working_folder"),
            (secret.to_str().unwrap().into(), StatusCode::FORBIDDEN, "outside_working_folder"),
            ("notes.txt".into(), StatusCode::BAD_REQUEST, "not_a_page"),
            ("missing.html".into(), StatusCode::NOT_FOUND, "not_found"),
            ("page/assets".into(), StatusCode::BAD_REQUEST, "not_a_page"),
            ("".into(), StatusCode::BAD_REQUEST, "bad_request"),
        ];
        if cfg!(unix) {
            refused.push(("escape/secret.html".into(), StatusCode::FORBIDDEN, "outside_working_folder"));
            refused.push(("escape".into(), StatusCode::FORBIDDEN, "outside_working_folder"));
        }
        for (path, status, code) in &refused {
            let a = w.show(path, "Nope").await;
            assert_eq!(a.status, *status, "{path}: {}", a.text());
            assert_eq!(a.json()["code"], *code, "{path}");
        }
        // A blank title, and no runtime token.
        assert_eq!(w.show("page", "  ").await.status, StatusCode::BAD_REQUEST);
        let a = w.send("POST", "/api/a2a/web-screens", None, &[], Some(json!({ "path": "page", "title": "x" }))).await;
        assert_eq!(a.status, StatusCode::UNAUTHORIZED);

        assert!(w.screens().await.is_empty());
        assert!(w.web_cards().is_empty());

        // Through the MCP tool, the refusal is a tool error with a fixed sentence.
        let runtime = w.a2a.store().issue_token(&w.session).unwrap();
        let url = w.url.clone();
        let frame = tokio::task::spawn_blocking(move || {
            call_mcp_tool(&url, &runtime, json!({ "path": "../secret/secret.html", "title": "x" }))
        })
        .await
        .unwrap();
        assert_eq!(frame["result"]["isError"], true, "{frame}");
        assert!(frame["result"]["content"][0]["text"].as_str().unwrap().contains("working folder"), "{frame}");
        assert!(w.screens().await.is_empty());
    })
    .await;
}

// ---- (2) a registered CLI that serves a page ------------------------------------------------

/// Answers every request with what it received: `{method, target, headers, body}`.
async fn echo(req: Request<Body>) -> axum::Json<Value> {
    let (parts, body) = req.into_parts();
    let body = body.collect().await.unwrap().to_bytes();
    let headers: BTreeMap<String, String> =
        parts.headers.iter().map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string())).collect();
    axum::Json(json!({
        "method": parts.method.as_str(),
        "target": parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or("/"),
        "headers": headers,
        "body": String::from_utf8_lossy(&body),
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_s20_a_cli_with_web_lists_its_screen_only_while_its_port_listens() {
    within(async {
        let w = world().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let upstream = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(echo)).await.unwrap();
        });

        // `deny_unknown_fields` stays: an unknown field inside `web` is refused.
        let bad = json!({ "id": "dash", "name": "Dash", "command": "dash",
                          "web": { "port": port, "path": "/ui", "extra": 1 } });
        assert!(w.owner("POST", "/api/tools/clis", Some(bad)).await.status.is_client_error());
        let cli = json!({ "id": "dash", "name": "Dash", "command": "dash", "web": { "port": port, "path": "/ui" } });
        let a = w.owner("POST", "/api/tools/clis", Some(cli)).await;
        assert_eq!(a.status, StatusCode::CREATED, "{}", a.text());

        let listed = w.owner("GET", "/api/tools", None).await.json();
        let row = listed["clis"].as_array().unwrap().iter().find(|c| c["id"] == "dash").unwrap().clone();
        assert_eq!(row["web"], json!({ "port": port, "path": "/ui", "screen": "cli-dash" }));
        let screen = w.owner("GET", "/api/web/cli-dash", None).await;
        assert_eq!(screen.status, StatusCode::OK, "{}", screen.text());
        assert_eq!(screen.json()["source"], json!({ "kind": "cli", "cli": "dash" }));

        // The entry is the CLI's page path; Ember's credentials do not reach the page.
        let a = w
            .send("GET", "/api/web/cli-dash/", Some(&w.token), &[("cookie", "ember=1"), ("x-page", "kept")], None)
            .await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text());
        let seen = a.json();
        assert_eq!(seen["target"], "/ui");
        assert_eq!(seen["headers"]["x-page"], "kept");
        assert!(seen["headers"].get("authorization").is_none(), "{seen}");
        assert!(seen["headers"].get("cookie").is_none(), "{seen}");
        // Method, query and body pass through.
        let a = w
            .send("POST", "/api/web/cli-dash/api/save?draft=1", Some(&w.token), &[], Some(json!({ "n": 1 })))
            .await;
        let seen = a.json();
        assert_eq!(seen["method"], "POST");
        assert_eq!(seen["target"], "/api/save?draft=1");
        assert_eq!(seen["body"], json!({ "n": 1 }).to_string());

        // Nothing listens any more: the CLI is listed without a screen.
        upstream.abort();
        let _ = upstream.await;
        let listed = w.owner("GET", "/api/tools", None).await.json();
        let row = listed["clis"].as_array().unwrap().iter().find(|c| c["id"] == "dash").unwrap().clone();
        assert_eq!(row["web"]["port"], port);
        assert!(row["web"].get("screen").is_none_or(Value::is_null), "{row}");
    })
    .await;
}

// ---- (3) serving ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_s20_a_files_screen_serves_the_entry_and_assets_and_never_leaves_its_root() {
    within(async {
        let w = world().await;
        let id = w.show("page", "Dashboard").await.json()["id"].as_str().unwrap().to_string();

        let a = w.owner("GET", &format!("/api/web/{id}/"), None).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text());
        assert_eq!(a.text(), "<h1>dashboard</h1>");
        assert!(a.content_type().starts_with("text/html"), "{}", a.content_type());
        let a = w.owner("GET", &format!("/api/web/{id}/assets/app.js"), None).await;
        assert_eq!(a.status, StatusCode::OK);
        assert_eq!(a.text(), "console.log('app')");
        assert!(a.content_type().starts_with("text/javascript"), "{}", a.content_type());
        assert_eq!(w.owner("GET", &format!("/api/web/{id}/missing.css"), None).await.status, StatusCode::NOT_FOUND);

        let mut escapes = vec![
            format!("/api/web/{id}/../single.html"),
            format!("/api/web/{id}/%2E%2E/single.html"),
            format!("/api/web/{id}/..%2Fsingle.html"),
            format!("/api/web/{id}/assets/../../single.html"),
            format!("/api/web/{id}//etc/passwd"),
        ];
        if cfg!(unix) {
            escapes.push(format!("/api/web/{id}/leak.html"));
        }
        for uri in escapes {
            let a = w.owner("GET", &uri, None).await;
            assert_eq!(a.status, StatusCode::NOT_FOUND, "{uri}: {}", a.text());
            assert!(!a.text().contains("secret") && !a.text().contains("single"), "{uri}");
        }

        // DELETE removes the screen.
        assert_eq!(w.owner("DELETE", &format!("/api/web/{id}"), None).await.status, StatusCode::NO_CONTENT);
        assert_eq!(w.owner("GET", &format!("/api/web/{id}"), None).await.status, StatusCode::NOT_FOUND);
        assert_eq!(w.owner("GET", &format!("/api/web/{id}/"), None).await.status, StatusCode::NOT_FOUND);
    })
    .await;
}

// ---- (4) snapshot ----------------------------------------------------------------------------

/// The entries of a ustar archive (with pax `path` records): name to content (`None` for a folder).
fn untar(mut data: &[u8]) -> BTreeMap<String, Option<Vec<u8>>> {
    fn octal(field: &[u8]) -> usize {
        let s = std::str::from_utf8(field).unwrap().trim_matches(|c: char| c == '\0' || c == ' ');
        usize::from_str_radix(s, 8).unwrap_or(0)
    }
    fn text(field: &[u8]) -> String {
        let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
        String::from_utf8(field[..end].to_vec()).unwrap()
    }
    let mut out = BTreeMap::new();
    let mut long_name: Option<String> = None;
    while data.len() >= 512 {
        let header = &data[..512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        assert_eq!(&header[257..263], b"ustar\0", "a ustar header");
        let size = octal(&header[124..136]);
        let body = &data[512..512 + size];
        let prefix = text(&header[345..500]);
        let name = text(&header[0..100]);
        let name = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        match header[156] {
            b'x' => {
                let records = String::from_utf8(body.to_vec()).unwrap();
                long_name = records.lines().find_map(|r| r.split_once("path=").map(|(_, p)| p.to_string()));
            }
            kind => {
                let name = long_name.take().unwrap_or(name);
                let content = if kind == b'5' { None } else { Some(body.to_vec()) };
                out.insert(name, content);
            }
        }
        data = &data[512 + size.div_ceil(512) * 512..];
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_s20_the_snapshot_of_a_files_screen_holds_exactly_its_folder() {
    within(async {
        let w = world().await;
        let id = w.show("page", "Dashboard").await.json()["id"].as_str().unwrap().to_string();
        let a = w.owner("GET", &format!("/api/web-snapshots/{id}"), None).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text());
        assert_eq!(a.content_type(), "application/x-tar");
        let entries = untar(&a.body);
        let want: BTreeMap<String, Option<Vec<u8>>> = [
            ("assets/".to_string(), None),
            ("assets/app.js".to_string(), Some(b"console.log('app')".to_vec())),
            ("index.html".to_string(), Some(b"<h1>dashboard</h1>".to_vec())),
        ]
        .into_iter()
        .collect();
        // `leak.html` points outside the folder, so it is not part of it.
        assert_eq!(entries, want);

        // A CLI screen needs its server too.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let cli = json!({ "id": "dash", "name": "Dash", "command": "dash", "web": { "port": port, "path": "/" } });
        assert_eq!(w.owner("POST", "/api/tools/clis", Some(cli)).await.status, StatusCode::CREATED);
        w.owner("GET", "/api/tools", None).await;
        let a = w.owner("GET", "/api/web-snapshots/cli-dash", None).await;
        assert_eq!(a.status, StatusCode::CONFLICT, "{}", a.text());
        assert_eq!(a.json(), json!({ "error": "needs_server", "code": "needs_server" }));
        drop(listener);
        assert_eq!(w.owner("GET", "/api/web-snapshots/nope", None).await.status, StatusCode::NOT_FOUND);
    })
    .await;
}

// ---- FR-S10, FR-S11 ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_s20_every_route_needs_the_token_and_passes_the_origin_rule() {
    within(async {
        let w = world().await;
        let id = w.show("page", "Dashboard").await.json()["id"].as_str().unwrap().to_string();
        let routes = [
            ("GET", "/api/web".to_string()),
            ("GET", format!("/api/web/{id}")),
            ("DELETE", format!("/api/web/{id}")),
            ("GET", format!("/api/web/{id}/")),
            ("GET", format!("/api/web/{id}/index.html")),
            ("GET", format!("/api/web-snapshots/{id}")),
            ("GET", format!("/api/web-native/{id}?os=linux&arch=x86_64")),
            ("POST", format!("/api/web-native/{id}")),
            ("GET", format!("/api/web-native/{id}/app?os=linux&arch=x86_64")),
            ("POST", format!("/api/web-native/{id}/page")),
        ];
        for (method, uri) in &routes {
            let a = w.send(method, uri, None, &[], None).await;
            assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{method} {uri}");
            let a = w.send(method, uri, Some("wrong-token"), &[], None).await;
            assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{method} {uri}");
            let a = w.send(method, uri, Some(&w.token), &[("origin", "https://evil.example")], None).await;
            assert_eq!(a.status, StatusCode::FORBIDDEN, "{method} {uri}");
        }
        // The screen is still there, and a native client (no Origin) with the token reads it.
        assert_eq!(w.owner("GET", &format!("/api/web/{id}/"), None).await.status, StatusCode::OK);
    })
    .await;
}

// ---- FR-L41.5: the native build ---------------------------------------------------------------

/// The query of an app for this computer.
fn here() -> String {
    format!("os={}&arch={}", std::env::consts::OS, std::env::consts::ARCH)
}

fn this_device() -> Value {
    json!({ "os": std::env::consts::OS, "arch": std::env::consts::ARCH })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_l41_5_a_server_that_cannot_build_says_why() {
    within(async {
        let w = world().await;
        let id = w.show("page", "Dashboard").await.json()["id"].as_str().unwrap().to_string();
        let uri = format!("/api/web-native/{id}");

        // Another system's app is not built here, whatever tools are installed.
        let a = w.owner("GET", &format!("{uri}?os=plan9&arch=mips"), None).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text());
        assert_eq!(a.json()["reason"]["code"], "other_system", "{}", a.text());
        // The report is there before anything is built.
        assert_eq!(a.json()["report"]["verdict"], "full", "{}", a.text());
        assert_eq!(a.json()["build"], json!({ "state": "none" }));

        // This computer has no Rust in its folders.
        let a = w.owner("GET", &format!("{uri}?{}", here()), None).await;
        assert_eq!(a.json()["reason"]["code"], "no_rust", "{}", a.text());
        let a = w.owner("POST", &uri, Some(this_device())).await;
        assert_eq!(a.status, StatusCode::CONFLICT, "{}", a.text());
        assert_eq!(a.json()["code"], "no_rust");
        assert!(a.json()["error"].as_str().unwrap().contains("rustup.rs"), "{}", a.text());
        let a = w.owner("GET", &format!("{uri}/app?{}", here()), None).await;
        assert_eq!((a.status, a.json()["code"].clone()), (StatusCode::NOT_FOUND, json!("not_built")));

        // A page with nothing to draw, and a screen that is not there.
        write(&w.root.join("work/empty/index.html"), "<body><script>go()</script></body>");
        let empty = w.show("empty", "Empty").await.json()["id"].as_str().unwrap().to_string();
        let a = w.owner("GET", &format!("/api/web-native/{empty}?{}", here()), None).await;
        assert_eq!((a.status, a.json()["code"].clone()), (StatusCode::UNPROCESSABLE_ENTITY, json!("not_translatable")));
        assert_eq!(w.owner("GET", &format!("/api/web-native/nope?{}", here()), None).await.status, StatusCode::NOT_FOUND);
    })
    .await;
}

/// Stand-ins for the tools: `cargo` says its version, writes down the environment it got and
/// makes a program out of the generated `main.rs`; it waits while `hold` is there and fails
/// while `broken` is.
#[cfg(unix)]
fn install_tools(w: &World, version: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let tools = w._dir.path().join("tools");
    let script = |name: &str, body: &str| {
        write(&tools.join(name), &format!("#!/bin/sh\n{body}\n"));
        std::fs::set_permissions(tools.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let at = tools.display();
    script("cc", "echo cc 1");
    script("xcode-select", "echo /tools");
    script(
        "cargo",
        &format!(
            "export PATH=/usr/bin:/bin\n\
             if [ \"$1\" = --version ]; then echo 'cargo {version} (x)'; exit 0; fi\n\
             echo \"$*\" > '{at}/args'; env > '{at}/env'\n\
             while [ -e '{at}/hold' ]; do sleep 0.05; done\n\
             if [ -e '{at}/broken' ]; then echo 'error: linking failed' >&2; exit 101; fi\n\
             for a; do target=\"$a\"; done\n\
             mkdir -p \"$target/release\" && cp src/main.rs \"$target/release/ember-web-app\""
        ),
    );
    tools
}

#[cfg(unix)]
async fn ended(w: &World, id: &str) -> Value {
    loop {
        let a = w.owner("GET", &format!("/api/web-native/{id}?{}", here()), None).await;
        let build = a.json()["build"].clone();
        if build["state"] != "building" {
            return build;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_l41_5_the_server_builds_the_page_and_hands_out_the_program() {
    within(async {
        let w = world().await;
        let tools = install_tools(&w, "1.101.0");
        let id = w.show("page", "Dashboard").await.json()["id"].as_str().unwrap().to_string();
        let uri = format!("/api/web-native/{id}");
        let app = format!("{uri}/app?{}", here());

        write(&tools.join("hold"), "");
        let a = w.owner("POST", &uri, Some(this_device())).await;
        assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text());
        assert_eq!(a.json()["build"]["state"], "building");
        assert_eq!(a.json()["reason"], Value::Null);
        // Asked again it is the same build; another screen waits for it to end.
        assert_eq!(w.owner("POST", &uri, Some(this_device())).await.status, StatusCode::ACCEPTED);
        let other = w.show("single.html", "Single").await.json()["id"].as_str().unwrap().to_string();
        let a = w.owner("POST", &format!("/api/web-native/{other}"), Some(this_device())).await;
        assert_eq!((a.status, a.json()["code"].clone()), (StatusCode::CONFLICT, json!("busy")));
        assert_eq!(w.owner("GET", &app, None).await.status, StatusCode::NOT_FOUND);

        std::fs::remove_file(tools.join("hold")).unwrap();
        assert_eq!(ended(&w, &id).await, json!({ "state": "done" }));
        let a = w.owner("GET", &app, None).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text());
        assert_eq!(a.content_type(), "application/octet-stream");
        assert!(a.text().contains("dashboard"), "{}", a.text());

        // The crates of the lock file, and nothing of this server's environment but the list.
        let args = std::fs::read_to_string(tools.join("args")).unwrap();
        assert!(args.starts_with("build --release --locked --target-dir "), "{args}");
        let env = std::fs::read_to_string(tools.join("env")).unwrap();
        assert!(env.contains("CARGO_BUILD_JOBS="), "{env}");
        assert!(!env.contains("CARGO_MANIFEST_DIR="), "a variable of the server reached the build: {env}");

        // The page changed: what was built is not its app any more.
        write(&w.root.join("work/page/index.html"), "<h1>second</h1>");
        assert_eq!(ended(&w, &id).await, json!({ "state": "none" }));
        assert_eq!(w.owner("GET", &app, None).await.status, StatusCode::NOT_FOUND);

        // A failed build shows cargo's words and can be asked for again.
        write(&tools.join("broken"), "");
        assert_eq!(w.owner("POST", &uri, Some(this_device())).await.status, StatusCode::ACCEPTED);
        assert_eq!(ended(&w, &id).await, json!({ "state": "failed", "error": "error: linking failed" }));
        std::fs::remove_file(tools.join("broken")).unwrap();
        assert_eq!(w.owner("POST", &uri, Some(this_device())).await.status, StatusCode::ACCEPTED);
        assert_eq!(ended(&w, &id).await, json!({ "state": "done" }));
        assert!(w.owner("GET", &app, None).await.text().contains("second"));

        // Removing the screen removes its program.
        let kept = w._dir.path().join("data/web-native/apps").join(&id);
        assert!(kept.is_dir());
        assert_eq!(w.owner("DELETE", &format!("/api/web/{id}"), None).await.status, StatusCode::NO_CONTENT);
        assert!(!kept.exists());
    })
    .await;
}

/// FR-L41.1 (4): a page drawn by script is built from what a window captured, and only when the
/// capture is named. What was typed into it is not in the answer or the program.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_l41_5_a_captured_page_is_built_in_place_of_the_file() {
    within(async {
        let w = world().await;
        install_tools(&w, "1.101.0");
        write(&w.root.join("work/drawn/index.html"), "<body><div id=r></div><script>draw()</script></body>");
        let id = w.show("drawn", "Drawn").await.json()["id"].as_str().unwrap().to_string();
        let uri = format!("/api/web-native/{id}");
        let capture = |html: &str| json!({ "base": "", "html": html });

        let html = "<title>Dash</title><table><tr><td>Seoul<td>42</table><input value=typed-name><script></script>";
        let a = w.owner("POST", &format!("{uri}/page"), Some(capture(html))).await;
        assert_eq!(a.status, StatusCode::CREATED, "{}", a.text());
        let page = a.json()["page"].as_str().unwrap().to_string();

        let a = w.owner("GET", &format!("{uri}?{}&page={page}", here()), None).await;
        assert_eq!(a.json()["contents"], json!({ "title": "Dash", "text": "Seoul 42", "chars": 8, "images": 0 }), "{}", a.text());
        assert_eq!(a.json()["build"]["state"], "none");
        assert!(!a.text().contains("typed-name"), "{}", a.text());
        // Without the name it is the file, which has no words.
        let a = w.owner("GET", &format!("{uri}?{}", here()), None).await;
        assert_eq!(a.json()["contents"]["text"], "", "{}", a.text());

        let wanted = json!({ "os": std::env::consts::OS, "arch": std::env::consts::ARCH, "page": page });
        let a = w.owner("POST", &uri, Some(wanted)).await;
        assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text());
        let app = format!("{uri}/app?{}&page={page}", here());
        let program = loop {
            let a = w.owner("GET", &app, None).await;
            if a.status == StatusCode::OK {
                break a.text();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(program.contains("Seoul") && !program.contains("typed-name"), "{program}");
        assert_eq!(w.owner("GET", &format!("{uri}/app?{}", here()), None).await.json()["code"], "not_built");

        // The next capture takes its place, and a screen that is not there has none.
        assert_eq!(w.owner("POST", &format!("{uri}/page"), Some(capture("<p>next"))).await.status, StatusCode::CREATED);
        let a = w.owner("GET", &app, None).await;
        assert_eq!((a.status, a.json()["code"].clone()), (StatusCode::NOT_FOUND, json!("no_page")));
        let a = w.owner("POST", "/api/web-native/nope/page", Some(capture("<p>x"))).await;
        assert_eq!(a.status, StatusCode::NOT_FOUND);
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_l41_5_an_old_rust_is_named() {
    within(async {
        let w = world().await;
        install_tools(&w, "1.80.1");
        let id = w.show("page", "Dashboard").await.json()["id"].as_str().unwrap().to_string();
        let a = w.owner("GET", &format!("/api/web-native/{id}?{}", here()), None).await;
        assert_eq!(a.json()["reason"]["code"], "old_rust", "{}", a.text());
        assert!(a.json()["reason"]["error"].as_str().unwrap().contains("1.80.1"), "{}", a.text());
    })
    .await;
}

/// The same with this computer's own cargo and compiler, and the built app started on a screen.
/// It needs the network, a display and many minutes, so only `test-native-build.yml` runs it. The
/// line that starts `NATIVE-BUILD` holds what it measured.
#[cfg(all(unix, feature = "native-build"))]
mod native_build {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    /// What compose-rust prints once a window's first frame is drawn.
    const FIRST_FRAME: &str = "compose-rust: first frame drawn";
    /// The longest the app may take to draw it. A CI runner draws without a graphics card.
    const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(120);

    const PAGE: &str = r##"<!doctype html>
<html lang="en"><head><title>Sales {board}</title>
<link rel="stylesheet" href="assets/site.css">
<style>.grid { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; }</style>
</head><body>
<header style="display: flex; gap: 8px"><h1>Sales {2027}</h1><img src="assets/mark.svg" alt="mark"></header>
<main class="grid">
  <section><h2>Cities</h2><table><thead><tr><th>City</th><th>Sold</th></tr></thead>
  <tbody><tr><td>서울</td><td>42</td></tr><tr><td>Busan</td><td>17</td></tr></tbody></table></section>
  <section><h2>Chart</h2><svg width="120" height="40" viewBox="0 0 120 40"><rect width="42" height="40" fill="currentColor"/></svg>
  <ul><li>one</li><li><a href="#x">two</a></li></ul></section>
  <form><label for="q">Query</label><input id="q" type="text" value="a"><select><option selected>One</option></select><button>Go</button></form>
</main></body></html>"##;

    /// The build of `id`, asked for and waited for, and the seconds it took.
    async fn build(w: &World, id: &str) -> u64 {
        let begun = Instant::now();
        let a = w.owner("POST", &format!("/api/web-native/{id}"), Some(this_device())).await;
        assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text());
        // The server ends a build after an hour by itself. Each question starts cargo and the
        // compiler for their versions, so they are seconds apart.
        let end = loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let a = w.owner("GET", &format!("/api/web-native/{id}?{}", here()), None).await;
            let build = a.json()["build"].clone();
            if build["state"] != "building" {
                break build;
            }
        };
        assert_eq!(end["state"], "done", "{}", end["error"].as_str().unwrap_or_default());
        begun.elapsed().as_secs()
    }

    fn size_of(path: &Path) -> u64 {
        let meta = std::fs::symlink_metadata(path).unwrap();
        if !meta.is_dir() {
            return meta.len();
        }
        std::fs::read_dir(path).unwrap().map(|e| size_of(&e.unwrap().path())).sum()
    }

    /// Starts `program` with its output in `log`, and ends it once its window has drawn.
    fn first_frame(program: &Path, log: &Path) -> Duration {
        let out = std::fs::File::create(log).unwrap();
        let begun = Instant::now();
        let mut app = Command::new(program)
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .expect("the built app starts");
        let said = || String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned();
        let drawn = loop {
            if said().contains(FIRST_FRAME) {
                break Ok(begun.elapsed());
            }
            if let Some(status) = app.try_wait().unwrap() {
                break Err(format!("the app ended ({status}) before its window drew"));
            }
            if begun.elapsed() > FIRST_FRAME_TIMEOUT {
                break Err(format!("no window drew within {} s", FIRST_FRAME_TIMEOUT.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let _ = app.kill();
        let _ = app.wait();
        drawn.unwrap_or_else(|why| panic!("{why}:\n{}", said()))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fr_l41_5_a_real_cargo_builds_an_app_whose_window_draws() {
        let w = world_with(tempfile::tempdir().unwrap(), web::native::Tools::from_env()).await;
        let page = w.root.join("work/page");
        write(&page.join("index.html"), PAGE);
        write(&page.join("assets/site.css"), "body { margin: 0; font-family: sans-serif; } h1 { color: #336; }");
        write(
            &page.join("assets/mark.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><circle cx="12" cy="12" r="10" fill="#c33"/></svg>"##,
        );
        // The world's page has a script file that this page does not name.
        let id = w.show("page", "Sales").await.json()["id"].as_str().unwrap().to_string();
        let a = w.owner("GET", &format!("/api/web-native/{id}?{}", here()), None).await;
        assert_eq!(a.json()["reason"], Value::Null, "{}", a.text());
        assert_eq!(a.json()["report"]["verdict"], "full", "{}", a.text());

        let first = build(&w, &id).await;
        let a = w.owner("GET", &format!("/api/web-native/{id}/app?{}", here()), None).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text());
        // What the client does with it: one file in a folder of its own.
        let program = w._dir.path().join("installed/program");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, &a.body).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let log = w._dir.path().join("app.log");
        let drawn = tokio::task::spawn_blocking(move || first_frame(&program, &log)).await.unwrap();

        // Another text on the page: only the app itself is built again.
        write(&page.join("index.html"), &PAGE.replace("Busan", "Daegu"));
        let next = build(&w, &id).await;

        const MB: u64 = 1_000_000;
        // The harness leaves the test's name without a line end, so this starts a line.
        println!(
            "\nNATIVE-BUILD os={} arch={} first_build_s={first} next_build_s={next} program_mb={} kept_mb={} first_frame_ms={}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            a.body.len() as u64 / MB,
            size_of(&w._dir.path().join("data/web-native")) / MB,
            drawn.as_millis(),
        );
    }
}
