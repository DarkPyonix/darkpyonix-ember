//! FR-X12a (D66): the owner opens a loopback forward on the server's machine to a computer's
//! DarkPyonix manager under `/api/computers/{id}/manager-forward`, against real nodes on the
//! in-memory transport (registered by peer id, FR-X9h) and a manager stand-in.

#[path = "mem_node/mod.rs"]
mod mem_node;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::editor_manager::{EditorRelays, ManagerSource};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::AgentAdapter;
use ember_server::computers::{self, Registry};
use ember_server::session::Sessions;
use ember_server::store::Store;
use mem_node::MemNet;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const NODE_TOKEN: &str = "node-token";
const MANAGER_TOKEN: &str = "manager-master-token";

async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), f).await.expect("timed out")
}

/// A manager stand-in: reads a whole request (the client half-closes after it) and answers 200
/// with the request's length when it carries the manager's Bearer token, else 401.
async fn manager() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = Vec::new();
                if stream.read_to_end(&mut request).await.is_err() {
                    return;
                }
                let request = String::from_utf8_lossy(&request);
                let bearer = format!("authorization: bearer {MANAGER_TOKEN}\r\n");
                let answer = if request.to_ascii_lowercase().contains(&bearer) {
                    let body = format!("{{\"received\":{}}}", request.len());
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                } else {
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".to_string()
                };
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    addr
}

fn kernels_request() -> String {
    format!(
        "GET /api/kernels HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {MANAGER_TOKEN}\r\nConnection: close\r\n\r\n"
    )
}

/// Sends `request` to `port` on loopback, half-closes, and reads the whole answer.
async fn exchange(port: u16, request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    String::from_utf8(answer).unwrap()
}

/// Waits until nothing accepts on `port` any more (a closed forward stops listening as its
/// accept task ends).
async fn stops_accepting(port: u16) {
    loop {
        if TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

struct Server {
    base: String,
    http: reqwest::Client,
    _mem: MemNet,
}

impl Server {
    /// A server with the computers and manager-forward routes, and one node registered as `box`
    /// whose editor work uses `source`. Answers the server and the computer's id.
    async fn with_node(source: ManagerSource) -> (Server, String) {
        let mem = MemNet::new();
        let cfg = NodeConfig::new(NODE_TOKEN, vec![std::env::temp_dir()]);
        let node = mem.serve(Node::with_editor(cfg, Arc::new(EditorRelays::new(source))).unwrap());
        let store = Arc::new(Store::open_in_memory().unwrap());
        let adapters: Vec<Arc<dyn AgentAdapter>> = vec![Arc::new(ScriptedAdapter)];
        let sessions = Sessions::new(store.clone(), adapters);
        let computers = mem.computers(Registry::new(store));
        let app = computers::manager_forward::router(computers.clone()).merge(computers::api::router(computers, sessions));
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let server = Server { base, http: reqwest::Client::new(), _mem: mem };
        let r = server
            .http
            .post(format!("{}/api/computers", server.base))
            .json(&json!({ "name": "box", "peer": node.addr.peer.to_string() }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 201);
        let id = r.json::<Value>().await.unwrap()["id"].as_str().unwrap().to_string();
        (server, id)
    }

    fn url(&self, id: &str) -> String {
        format!("{}/api/computers/{id}/manager-forward", self.base)
    }

    async fn get(&self, id: &str) -> (u16, Value) {
        let r = self.http.get(self.url(id)).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    async fn open(&self, id: &str) -> (u16, Value) {
        let r = self.http.post(self.url(id)).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    async fn close(&self, id: &str) -> u16 {
        self.http.delete(self.url(id)).send().await.unwrap().status().as_u16()
    }
}

fn closed(id: &str) -> Value {
    json!({ "computer_id": id, "open": false, "port": null, "url": null })
}

#[tokio::test]
async fn fr_x12_manager_forward_opens_reuses_and_closes_a_loopback_port() {
    within(async {
        let manager = manager().await;
        let (s, id) = Server::with_node(ManagerSource::fixed(format!("http://{manager}"), MANAGER_TOKEN)).await;

        assert_eq!(s.get(&id).await, (200, closed(&id)));

        let (status, body) = s.open(&id).await;
        assert_eq!(status, 200, "{body}");
        let port = u16::try_from(body["port"].as_u64().unwrap()).unwrap();
        assert_eq!(body, json!({ "computer_id": id, "open": true, "port": port, "url": format!("http://127.0.0.1:{port}") }));

        // Through the port, the manager answers with its own token, byte for byte.
        let request = kernels_request();
        let answer = exchange(port, &request).await;
        let reply = format!("{{\"received\":{}}}", request.len());
        assert_eq!(answer, format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()));

        // A second open answers the same forward.
        assert_eq!(s.open(&id).await, (200, body.clone()));
        assert_eq!(s.get(&id).await, (200, body));

        assert_eq!(s.close(&id).await, 204);
        assert_eq!(s.get(&id).await, (200, closed(&id)));
        stops_accepting(port).await;
        assert_eq!(s.close(&id).await, 204, "closing a closed forward");
    })
    .await;
}

#[tokio::test]
async fn fr_x12_manager_forward_closes_when_the_computer_is_removed() {
    within(async {
        let manager = manager().await;
        let (s, id) = Server::with_node(ManagerSource::fixed(format!("http://{manager}"), MANAGER_TOKEN)).await;
        let (status, body) = s.open(&id).await;
        assert_eq!(status, 200, "{body}");
        let port = u16::try_from(body["port"].as_u64().unwrap()).unwrap();

        let r = s.http.delete(format!("{}/api/computers/{id}", s.base)).send().await.unwrap();
        assert!(r.status().is_success(), "{}", r.status());
        stops_accepting(port).await;
        assert_eq!(s.get(&id).await.0, 404);
    })
    .await;
}

#[tokio::test]
async fn fr_x12_manager_forward_reports_a_node_without_a_reachable_manager() {
    within(async {
        let (s, id) = Server::with_node(ManagerSource::none()).await;
        let (status, body) = s.open(&id).await;
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["code"], "manager_not_installed");
        assert_eq!(s.get(&id).await, (200, closed(&id)));

        // A port that was free a moment ago and has no listener now.
        let gone = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let (s, id) = Server::with_node(ManagerSource::fixed(format!("http://{gone}"), MANAGER_TOKEN)).await;
        let (status, body) = s.open(&id).await;
        assert_eq!(status, 502, "{body}");
        assert_eq!(body["code"], "manager_unreachable");
        assert_eq!(s.get(&id).await, (200, closed(&id)));
    })
    .await;
}

#[tokio::test]
async fn fr_x12_manager_forward_of_an_unknown_computer_is_404() {
    within(async {
        let (s, _) = Server::with_node(ManagerSource::none()).await;
        assert_eq!(s.get("nope").await.0, 404);
        assert_eq!(s.open("nope").await.0, 404);
        assert_eq!(s.close("nope").await, 404);
    })
    .await;
}
