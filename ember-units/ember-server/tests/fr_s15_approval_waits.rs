//! FR-S15: approval waits served by the API, from a scripted session whose approvals are
//! answered through the session API. The pairing, median, buckets and hours are unit tests in
//! `src/approval_waits.rs`.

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

fn sessions() -> Arc<Sessions> {
    let store = Arc::new(Store::open_in_memory().unwrap());
    Sessions::new(store, vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>])
}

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
async fn fr_s15_an_answered_approval_counts_once_and_an_open_one_is_pending() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    let rec = s
        .create(NewSession {
            project: "acme".into(),
            agent: AgentKind::Scripted,
            cwd: std::env::temp_dir(),
            model: None,
            title: "t".into(),
        })
        .unwrap();

    // The scripted agent asks for approval-1 on each turn.
    s.send(&rec.id, "one").await.unwrap();
    wait_status(&s, &rec.id, SessionStatus::WaitingForApproval).await;
    let (st, v) = get(&app, "/api/approvals/waits").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["pending"], 1);
    assert_eq!(v["answered"], 0);
    assert!(v["median_ms"].is_null());

    s.answer(&rec.id, "approval-1", ApprovalDecision::AllowOnce).await.unwrap();
    wait_status(&s, &rec.id, SessionStatus::Finished).await;
    let (_, v) = get(&app, "/api/approvals/waits?days=7&tz_offset_min=540").await;
    assert_eq!(v["pending"], 0);
    assert_eq!(v["answered"], 1);
    assert!(v["median_ms"].as_i64().is_some_and(|m| m >= 0), "{v}");
    assert_eq!(v["buckets"].as_array().unwrap().len(), 5);
    assert_eq!(v["buckets"][0]["count"], 1, "answered at once: under a minute");
    assert_eq!(v["hours"].as_array().unwrap().iter().map(|h| h.as_u64().unwrap()).sum::<u64>(), 1);

    let (_, v) = get(&app, "/api/approvals/waits?project=other").await;
    assert_eq!(v["answered"], 0);
    let (st, _) = get(&app, "/api/approvals/waits?tz_offset_min=100000").await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}
