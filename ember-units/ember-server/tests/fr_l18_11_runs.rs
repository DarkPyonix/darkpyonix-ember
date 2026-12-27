//! FR-L18.11 (#1413): the routes of an agent's runs. `GET /api/sessions/{id}/runs` lists them
//! newest first; the attach socket is read-only, sends the kept output, the live tail and the
//! exit, and refuses anything the client sends.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::runs::{self, RunInfo, Runs};
use ember_server::session::Sessions;
use ember_server::store::Store;
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn serve(store: Arc<Store>, runs: Arc<Runs>) -> String {
    let adapters: Vec<Arc<dyn AgentAdapter>> = vec![Arc::new(ScriptedAdapter)];
    let sessions = Sessions::new(store, adapters);
    let app = runs::router(runs, sessions);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

async fn next(ws: &mut Ws) -> Option<Value> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match ws.next().await? {
                Ok(Message::Text(t)) => return Some(serde_json::from_str(t.as_str()).unwrap()),
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => continue,
            }
        }
    })
    .await
    .expect("a frame within 10 s")
}

fn data(v: &Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(v["data"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn fr_l18_11_the_runs_list_and_attach_are_read_only() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let s = store.create_session("p", AgentKind::Scripted, "/w", None, "t").unwrap();
    let runs = Runs::open_in_memory().unwrap();
    let base = serve(store, runs.clone()).await;
    let c = reqwest::Client::new();

    let done = runs.recorder(&s.id).start(vec!["echo".into(), "one".into()], "/w");
    let done_id = done.id();
    done.output(b"one\n");
    done.exit(Some(0), None);
    let live = runs.recorder(&s.id).start(vec!["sh".into(), "-c".into(), "sleep 1".into()], "/w");
    let live_id = live.id();
    live.output(b"start ");

    let list: Vec<RunInfo> = c.get(format!("http://{base}/api/sessions/{}/runs", s.id)).send().await.unwrap().json().await.unwrap();
    assert_eq!(list.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), vec![live_id.as_str(), done_id.as_str()], "newest first");
    let r = c.get(format!("http://{base}/api/sessions/nope/runs")).send().await.unwrap();
    assert_eq!(r.status(), 404, "an unknown session");

    // An ended run: attached, its output, its exit, then the socket closes.
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{base}/api/sessions/{}/runs/{done_id}/attach", s.id)).await.unwrap();
    let first = next(&mut ws).await.unwrap();
    assert_eq!(first["type"], "attached");
    assert_eq!(first["run"]["id"], done_id.as_str());
    let out = next(&mut ws).await.unwrap();
    assert_eq!((out["type"].as_str(), data(&out)), (Some("output"), b"one\n".to_vec()));
    let exit = next(&mut ws).await.unwrap();
    assert_eq!((exit["type"].as_str(), exit["code"].as_i64()), (Some("exit"), Some(0)));
    assert!(next(&mut ws).await.is_none());

    // A live run: the kept output, input refused, the live tail, then the exit.
    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{base}/api/sessions/{}/runs/{live_id}/attach", s.id)).await.unwrap();
    assert_eq!(next(&mut ws).await.unwrap()["type"], "attached");
    assert_eq!(data(&next(&mut ws).await.unwrap()), b"start ".to_vec());
    ws.send(Message::text(r#"{"type":"input","data":"bHM="}"#)).await.unwrap();
    let refused = next(&mut ws).await.unwrap();
    assert_eq!((refused["type"].as_str(), refused["reason"].as_str()), (Some("refused"), Some("read_only")));
    live.output(b"end");
    live.exit(Some(2), None);
    assert_eq!(data(&next(&mut ws).await.unwrap()), b"end".to_vec());
    let exit = next(&mut ws).await.unwrap();
    assert_eq!((exit["type"].as_str(), exit["code"].as_i64()), (Some("exit"), Some(2)));

    // An unknown run is not found.
    let other = format!("ws://{base}/api/sessions/{}/runs/missing/attach", s.id);
    assert!(tokio_tungstenite::connect_async(other).await.is_err(), "an unknown run is 404");
}
