//! FR-L23.2: per-member efficiency served by the API. The window across time zones, the order and
//! the counting rules are unit tests in `src/usage.rs`; this file checks the route itself.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use ember_server::agents::scripted::ScriptedAdapter;
use ember_server::agents::{AgentAdapter, AgentKind};
use ember_server::events::{AgentEvent, TurnOutcome};
use ember_server::owner::preferences::{Language, OwnerPreferences};
use ember_server::session::Sessions;
use ember_server::store::{SessionPatch, Store};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

fn sessions() -> Arc<Sessions> {
    let store = Arc::new(Store::open_in_memory().unwrap());
    Sessions::new(store, vec![Arc::new(ScriptedAdapter) as Arc<dyn AgentAdapter>])
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn ended(outcome: TurnOutcome) -> AgentEvent {
    AgentEvent::TurnEnded { outcome }
}

#[tokio::test]
async fn fr_l23_eff_route_lists_members_with_their_turns_and_tokens() {
    let s = sessions();
    let app = ember_server::api::router(s.clone());
    let store = s.store();
    let a = store.create_session("p", AgentKind::Scripted, "/", None, "a").unwrap();
    let b = store.create_session("p", AgentKind::Scripted, "/", None, "b").unwrap();
    let quiet = store.create_session("p", AgentKind::Scripted, "/", None, "quiet").unwrap();
    let archived = store.create_session("p", AgentKind::Scripted, "/", None, "archived").unwrap();
    store.append(&a.id, &AgentEvent::Usage { input_tokens: 90, output_tokens: 30 }).unwrap();
    store.append(&a.id, &ended(TurnOutcome::Completed)).unwrap();
    store.append(&a.id, &ended(TurnOutcome::Completed)).unwrap();
    store.append(&a.id, &ended(TurnOutcome::Failed)).unwrap();
    store.append(&b.id, &ended(TurnOutcome::Interrupted)).unwrap();
    store.append(&quiet.id, &AgentEvent::Usage { input_tokens: 1, output_tokens: 1 }).unwrap();
    store.append(&archived.id, &ended(TurnOutcome::Completed)).unwrap();
    store.update_session_meta(&archived.id, &SessionPatch { archived: Some(true), ..Default::default() }).unwrap();

    let (st, v) = get(&app, "/api/usage/members?days=7&tz=Asia/Seoul").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(v["from"].is_string() && v["to"].is_string());
    let members = v["members"].as_array().unwrap();
    let ids: Vec<&str> = members.iter().map(|m| m["session_id"].as_str().unwrap()).collect();
    assert_eq!(ids, [a.id.as_str(), b.id.as_str()], "no ended turn or archived: not a row");
    assert_eq!(members[0]["agent"], "scripted");
    assert_eq!(members[0]["completed"], 2);
    assert_eq!(members[0]["failed"], 1);
    assert_eq!(members[0]["interrupted"], 0);
    assert_eq!(members[0]["total_tokens"], 120);
    assert_eq!(members[0]["reported"], true);
    assert_eq!(members[1]["completed"], 0);
    assert_eq!(members[1]["failed"], 0);
    assert_eq!(members[1]["interrupted"], 1);
    assert_eq!(members[1]["reported"], false);
}

#[tokio::test]
async fn fr_l23_eff_unknown_zone_is_400_with_a_code() {
    let app = ember_server::api::router(sessions());
    let (st, v) = get(&app, "/api/usage/members?days=7&tz=Mars/Olympus").await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "unknown_time_zone");
    assert!(v["error"].as_str().unwrap().contains("Mars/Olympus"));
}

/// Without `tz` the window is the owner's time zone (FR-S27), the same as asking for it by name.
#[tokio::test]
async fn fr_l23_eff_without_tz_uses_the_owners_time_zone() {
    let s = sessions();
    let owner = OwnerPreferences { time_zone: Some("Pacific/Kiritimati".into()), language: Language::Ko, display_name: None };
    ember_server::owner::preferences::save(s.store(), &owner).unwrap();
    let app = ember_server::api::router(s);
    let (st, implied) = get(&app, "/api/usage/members?days=7").await;
    assert_eq!(st, StatusCode::OK, "{implied}");
    let (_, named) = get(&app, "/api/usage/members?days=7&tz=Pacific/Kiritimati").await;
    let (_, far_west) = get(&app, "/api/usage/members?days=7&tz=Pacific/Pago_Pago").await;
    assert_eq!(implied["from"], named["from"]);
    // +14:00 and -11:00 are 25 hours apart, so their local dates always differ.
    assert_ne!(implied["from"], far_west["from"]);
}
