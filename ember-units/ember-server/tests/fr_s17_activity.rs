//! FR-S17: a session's latest activity, served by the API and pushed with the event that changed
//! it. The scripted agent asks for `approval-1` on its turn; answering it moves the activity back
//! to the agent's message. The rules are unit tests in `src/activity.rs`.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::events::{ApprovalDecision, SessionStatus};
use ember_server::session::{NewSession, Sessions};
use ember_server::store::Store;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

async fn wait_status(s: &Arc<Sessions>, id: &str, want: SessionStatus) {
    for _ in 0..2000 {
        if s.store().session(id).unwrap().unwrap().status == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("session never reached {want:?}");
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn fr_s17_route_and_push_carry_the_open_approval_then_the_message() {
    let store = Arc::new(Store::open_in_memory().unwrap());
    let s = Sessions::new(store, vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>]);
    let app = ember_server::api::router(s.clone());
    let rec = s
        .create(NewSession { chat_mode: ember_server::store::ChatMode::Agent, project: "acme".into(), agent: AgentKind::Scripted, cwd: std::env::temp_dir(), model: None, title: "t".into() })
        .unwrap();
    let mut pushes = s.subscribe();

    s.send(&rec.id, "one").await.unwrap();
    wait_status(&s, &rec.id, SessionStatus::WaitingForApproval).await;
    let (st, v) = get(&app, "/api/sessions/activity?project=acme").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let rows = v.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["session_id"], rec.id.as_str());
    assert_eq!(rows[0]["kind"], "approval");
    assert!(rows[0]["at"].as_i64().is_some_and(|t| t > 0));

    s.answer(&rec.id, "approval-1", ApprovalDecision::AllowOnce).await.unwrap();
    wait_status(&s, &rec.id, SessionStatus::Finished).await;
    let (_, v) = get(&app, "/api/sessions/activity").await;
    assert_eq!(v[0]["kind"], "agent_message", "{v}");
    assert_eq!(v[0]["text"], "echo: one");

    // The pushes: the user message, the approval and the answer each carry the activity; a
    // tool call or usage report carries none.
    let pushed: Vec<Value> = std::iter::from_fn(|| pushes.try_recv().ok())
        .map(|p| serde_json::to_value(p).unwrap())
        .filter(|p| p["type"] == "event")
        .collect();
    let kind_of = |k: &str| pushed.iter().find(|p| p["event"]["event"]["kind"] == k).cloned().unwrap();
    assert_eq!(kind_of("user_message")["activity"]["kind"], "user_message");
    assert_eq!(kind_of("user_message")["activity"]["text"], "one");
    assert_eq!(kind_of("approval_requested")["activity"]["kind"], "approval");
    assert_eq!(kind_of("approval_resolved")["activity"]["kind"], "user_message");
    assert!(kind_of("usage").get("activity").is_none());
    let (_, v) = get(&app, "/api/sessions/activity?project=other").await;
    assert_eq!(v, serde_json::json!([]));
}
