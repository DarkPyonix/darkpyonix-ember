//! FR-S20: web screens, against a real `ember_node` on the in-memory transport (FR-X9h), the
//! server's routes behind the auth layer (FR-S9, FR-S10, FR-S11) and the real `ember-a2a mcp`
//! binary for the `web_screen_show` tool.
//!
//! The session's working folder is `<root>/work` on the node `box`; `<root>/secret` is inside the
//! node's root but outside that folder, so only the server's check keeps it out.

#[path = "composed/mem_node/mod.rs"]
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
use ember_network::node_proto::client::{shell, NodeClient};
use ember_network::node_proto::JobRequest;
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
    node: MemNode,
    mem: MemNet,
    _dir: tempfile::TempDir,
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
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
    let app = web::router(sessions.clone(), computers.clone(), a2a.clone()).merge(tools::router(store.clone(), mcp));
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
    World { guarded, url: format!("http://{addr}"), token, a2a, store, computer, session, root, node, mem, _dir: dir }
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
async fn fr_s20_web_screen_show_stores_a_screen_and_posts_the_web_card() {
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
async fn fr_s20_web_screen_show_refuses_a_path_outside_the_working_folder_and_stores_nothing() {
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

// ---- (3) and (4) a node port, and serving --------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_s20_a_port_screen_for_a_port_the_node_does_not_list_is_a_404() {
    within(async {
        let w = world().await;
        let unused = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let a = w.owner("POST", "/api/web", Some(json!({ "computer": w.computer, "port": unused, "title": "x" }))).await;
        assert_eq!(a.status, StatusCode::NOT_FOUND, "{}", a.text());
        let a = w.owner("POST", "/api/web", Some(json!({ "computer": "nope", "port": unused, "title": "x" }))).await;
        assert_eq!(a.status, StatusCode::NOT_FOUND, "{}", a.text());
        assert!(w.screens().await.is_empty());
    })
    .await;
}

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

/// The node job `python3 echo.py`: an HTTP server on 127.0.0.1 that answers what it received.
const PY_ECHO: &str = r#"import http.server, json
class H(http.server.BaseHTTPRequestHandler):
    def answer(self):
        n = int(self.headers.get('Content-Length') or 0)
        body = self.rfile.read(n).decode()
        out = json.dumps({'method': self.command, 'target': self.path,
                          'headers': {k.lower(): v for k, v in self.headers.items()}, 'body': body}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(out)))
        self.end_headers()
        self.wfile.write(out)
    do_GET = do_POST = answer
    def log_message(self, *a):
        pass
s = http.server.HTTPServer(('127.0.0.1', 0), H)
print(s.server_address[1], flush=True)
s.serve_forever()
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fr_s20_a_port_screen_proxies_through_the_node_and_drops_authorization() {
    within(async {
        let w = world().await;
        if Command::new("python3").arg("--version").output().is_err() {
            eprintln!("python3 is not installed: the node port proxy is not checked here");
            return;
        }
        let script = w.root.join("echo.py");
        std::fs::write(&script, PY_ECHO).unwrap();
        let nc = NodeClient::over_transport(w.mem.dialer(), w.node.addr.clone());
        let command = format!("python3 {}", script.display());
        let job = nc.start_job(&JobRequest { command: shell(&command, &w.root), label: None }).await.unwrap();
        let port: u16 = loop {
            let d = nc.job(&job.id, Some(4096)).await.unwrap();
            if let Some(p) = d.tail.lines().next().and_then(|l| l.trim().parse().ok()) {
                break p;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };

        let a = w.owner("POST", "/api/web", Some(json!({ "computer": w.computer, "port": port, "title": "Dev server" }))).await;
        assert_eq!(a.status, StatusCode::CREATED, "{}", a.text());
        let screen = a.json();
        assert_eq!(screen["source"], json!({ "kind": "port", "computer": w.computer, "port": port }));
        let id = screen["id"].as_str().unwrap();

        let a = w
            .send("GET", &format!("/api/web/{id}/hello?x=1"), Some(&w.token), &[("cookie", "ember=1"), ("x-page", "kept")], None)
            .await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.text());
        let seen = a.json();
        assert_eq!(seen["method"], "GET");
        assert_eq!(seen["target"], "/hello?x=1");
        assert_eq!(seen["headers"]["x-page"], "kept");
        assert!(seen["headers"].get("authorization").is_none(), "{seen}");
        assert!(seen["headers"].get("cookie").is_none(), "{seen}");
        let a = w.send("POST", &format!("/api/web/{id}/form"), Some(&w.token), &[], Some(json!({ "a": 1 }))).await;
        assert_eq!(a.json()["method"], "POST");
        assert_eq!(a.json()["body"], json!({ "a": 1 }).to_string());

        // (5) A port screen has no files to snapshot.
        let a = w.owner("GET", &format!("/api/web-snapshots/{id}"), None).await;
        assert_eq!(a.status, StatusCode::CONFLICT);
        assert_eq!(a.json(), json!({ "error": "needs_server", "code": "needs_server" }));
        nc.kill_job(&job.id, None).await.unwrap();
    })
    .await;
}

// ---- (5) snapshot ----------------------------------------------------------------------------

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
            ("POST", "/api/web".to_string()),
            ("GET", format!("/api/web/{id}")),
            ("DELETE", format!("/api/web/{id}")),
            ("GET", format!("/api/web/{id}/")),
            ("GET", format!("/api/web/{id}/index.html")),
            ("GET", format!("/api/web-snapshots/{id}")),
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
