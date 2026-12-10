//! FR-L18.5: a project's agent communication timeline served from what the server records: the
//! stored events folded into spans per session, and the A2A messages between the project's
//! sessions as hand-offs. The fold itself is tested in `src/timeline.rs`.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use ember_server::a2a::{A2a, A2aConfig, A2aStore};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::events::{AgentEvent, TurnOutcome};
use ember_server::session::Sessions;
use ember_server::store::{now_ms, SessionPatch, Store};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

struct World {
    store: Arc<Store>,
    a2a: Arc<A2a>,
    app: axum::Router,
}

fn world() -> World {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let sessions = Sessions::new(store.clone(), vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let a2a = A2a::new(sessions.clone(), A2aStore::open_in_memory().unwrap(), A2aConfig::new("http://127.0.0.1:1"));
    let app = ember_server::api::router(sessions).merge(ember_server::a2a::api::router(a2a.clone()));
    World { store, a2a, app }
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn turn(store: &Store, id: &str, outcome: TurnOutcome) {
    store.append(id, &AgentEvent::UserMessage { text: "go".into() }).unwrap();
    std::thread::sleep(Duration::from_millis(3));
    store
        .append(id, &AgentEvent::ToolCall { call_id: "c1".into(), name: "Bash".into(), input: json!({"command": "ls"}) })
        .unwrap();
    std::thread::sleep(Duration::from_millis(3));
    store.append(id, &AgentEvent::ToolResult { call_id: "c1".into(), output: String::new(), is_error: false }).unwrap();
    std::thread::sleep(Duration::from_millis(3));
    store.append(id, &AgentEvent::TurnEnded { outcome }).unwrap();
}

#[tokio::test]
async fn fr_l18_5_route_serves_lanes_and_handoffs_from_recorded_data() {
    let w = world();
    w.store.ensure_project("acme").unwrap();
    let dev = w.store.create_session("acme", AgentKind::Scripted, "/", None, "포트 설정").unwrap();
    std::thread::sleep(Duration::from_millis(3));
    let lead = w.store.create_session("acme", AgentKind::Scripted, "/", None, "리더").unwrap();
    let idle = w.store.create_session("acme", AgentKind::Scripted, "/", None, "쉬는 팀원").unwrap();
    let gone = w.store.create_session("acme", AgentKind::Scripted, "/", None, "보관됨").unwrap();
    let other = w.store.create_session("elsewhere", AgentKind::Scripted, "/", None, "남의 팀원").unwrap();
    let patch: ember_server::projects::ProjectPatch = serde_json::from_value(json!({ "leader_session": lead.id })).unwrap();
    w.store.patch_project("acme", &patch).unwrap();

    // The member works first; the leader's lane is still drawn on top.
    turn(&w.store, &dev.id, TurnOutcome::Completed);
    turn(&w.store, &lead.id, TurnOutcome::Failed);
    turn(&w.store, &gone.id, TurnOutcome::Completed);
    w.store.update_session_meta(&gone.id, &SessionPatch { archived: Some(true), ..Default::default() }).unwrap();
    turn(&w.store, &other.id, TurnOutcome::Completed);

    let a = w.a2a.store();
    let handoff = a.insert_message(&lead.id, &dev.id, None, "포트 설정을 맡아 주세요").unwrap();
    let report = a.insert_report(&dev.id, &lead.id, "끝났습니다").unwrap();
    a.insert_message(&lead.id, &other.id, None, "다른 프로젝트").unwrap();
    a.insert_channel_message("c1", "나", &dev.id, "사람이 쓴 말").unwrap();
    let to_archived = a.insert_message(&lead.id, &gone.id, None, "보관 전에 맡긴 일").unwrap();

    let before = now_ms();
    let (st, v) = get(&w.app, "/api/projects/acme/timeline").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["project"], "acme");
    let (from, to) = (v["from"].as_i64().unwrap(), v["to"].as_i64().unwrap());
    assert!(to >= before && to - from == 60 * 60 * 1000, "the default window is the last 60 minutes");

    let lanes = v["lanes"].as_array().unwrap();
    let ids: Vec<&str> = lanes.iter().map(|l| l["session_id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        [lead.id.as_str(), dev.id.as_str(), gone.id.as_str()],
        "leader first, then by first activity; the archived member keeps its lane; no idle or other project's lane"
    );
    assert!(!ids.contains(&idle.id.as_str()));
    assert_eq!(lanes[0]["leader"], true);
    assert_eq!(lanes[1]["leader"], false);
    assert_eq!((lanes[1]["archived"].clone(), lanes[2]["archived"].clone()), (json!(false), json!(true)));
    assert_eq!((lanes[1]["title"].clone(), lanes[1]["agent"].clone()), (json!("포트 설정"), json!("scripted")));

    let kinds = |l: &Value| l["spans"].as_array().unwrap().iter().map(|s| s["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(kinds(&lanes[1]), ["think", "tool", "think"]);
    assert_eq!(kinds(&lanes[0]), ["think", "tool", "fail"], "the failed turn's open span is a failure");
    for l in lanes {
        for s in l["spans"].as_array().unwrap() {
            let (start, end) = (s["start"].as_i64().unwrap(), s["end"].as_i64().unwrap());
            assert!(from <= start && start <= end && end <= to, "{s}");
        }
    }

    let h = v["handoffs"].as_array().unwrap();
    assert_eq!(h.len(), 3, "{h:?}");
    assert_eq!(
        (h[0]["id"].clone(), h[0]["from_session"].clone(), h[0]["to_session"].clone(), h[0]["at"].clone(), h[0]["report"].clone()),
        (json!(handoff.id), json!(lead.id), json!(dev.id), json!(handoff.created_at), json!(false))
    );
    assert_eq!((h[1]["id"].clone(), h[1]["report"].clone()), (json!(report.id), json!(true)));
    assert_eq!(
        (h[2]["id"].clone(), h[2]["to_session"].clone()),
        (json!(to_archived.id), json!(gone.id)),
        "a hand-off to a member archived later is kept"
    );
}

#[tokio::test]
async fn fr_l18_5_window_and_an_unknown_project() {
    let w = world();
    let s = w.store.create_session("acme", AgentKind::Scripted, "/", None, "팀원").unwrap();
    turn(&w.store, &s.id, TurnOutcome::Completed);
    std::thread::sleep(Duration::from_millis(5));

    // A window that starts after the work holds nothing.
    let since = now_ms() + 60 * 60 * 1000;
    let (st, v) = get(&w.app, &format!("/api/projects/acme/timeline?since={since}")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["from"], v["to"], "a future start is the present");
    assert_eq!(v["lanes"], json!([]));

    // A start older than a day is a day.
    let (_, v) = get(&w.app, "/api/projects/acme/timeline?since=0").await;
    assert_eq!(v["to"].as_i64().unwrap() - v["from"].as_i64().unwrap(), 24 * 60 * 60 * 1000);
    assert_eq!(v["lanes"].as_array().unwrap().len(), 1);
    assert_eq!(v["lanes"][0]["leader"], false, "a project without a leader has none");

    let (st, v) = get(&w.app, "/api/projects/nope/timeline").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!((v["lanes"].clone(), v["handoffs"].clone()), (json!([]), json!([])));
}
