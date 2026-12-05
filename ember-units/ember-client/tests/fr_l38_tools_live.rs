//! SPEC FR-L38 (#1181) against the server's Tools section as built (FR-S14, FR-S14a, lane D):
//! the client's `Api::tools` and `Api::set_tool_access`, the calls the Tools screen, the project's
//! 도구 접근 section and the session's 도구 접근 sheet make, driven against the real ember-server
//! binary (FR-D1 test hooks, `tests/server_bin`). Each scope is written and read back as the
//! screen reads it, and `effective_mode` gives what applies to the session.

#[path = "server_bin/mod.rs"]
mod server_bin;

use ember_client::core::api::{effective_mode, AccessLevel, AccessScope, Api, ApiError, ToolAccessEdit, ToolKind, ToolMode};
use ember_client::core::wire::NewSession;
use serde_json::json;

const CLI: &str = "gh-live";

fn edit(scope: AccessScope, id: Option<&str>, mode: Option<ToolMode>) -> ToolAccessEdit {
    ToolAccessEdit { scope, id: id.map(str::to_string), mode }
}

#[tokio::test(flavor = "multi_thread")]
async fn fr_l38_the_tools_screen_reads_and_edits_every_scope_on_the_server() {
    let Some(server) = server_bin::start(server_bin::Options::default()).await else { return };
    let api = Api::with_token(&server.url, Some(server.token.clone())).unwrap();

    // A CLI registered on the server (FR-X8) and one real conversation (FR-S14a).
    let r = server
        .request(reqwest::Method::POST, "/api/tools/clis")
        .json(&json!({ "id": CLI, "name": "GitHub CLI", "command": "gh" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::CREATED, "{:?}", r.text().await);
    let session = api
        .create_session(&NewSession {
            project: "acme".into(),
            agent: "scripted".into(),
            cwd: std::env::temp_dir().display().to_string(),
            model: None,
            title: Some("tools".into()),
            account: None,
            mode: None,
            effort: None,
            chat_mode: ember_client::core::wire::ChatMode::Agent,
            agent_profile: None,
        })
        .await
        .unwrap();

    // The catalogue lists it with no stored policy: a CLI defaults to ask (FR-S14).
    let catalog = api.tools().await.unwrap();
    let row = catalog.of(ToolKind::Cli).iter().find(|t| t.id == CLI).expect("the CLI is listed");
    assert_eq!(row.access.default, ToolMode::Ask);

    // The default, the project, the agent kind and the session, each through the client.
    for e in [
        edit(AccessScope::Default, None, Some(ToolMode::Allow)),
        edit(AccessScope::Project, Some("acme"), Some(ToolMode::Allow)),
        edit(AccessScope::Agent, Some("scripted"), Some(ToolMode::Ask)),
        edit(AccessScope::Session, Some(&session.id), Some(ToolMode::Allow)),
    ] {
        api.set_tool_access(ToolKind::Cli, CLI, &e).await.unwrap_or_else(|err| panic!("{e:?}: {err}"));
    }
    let access = api.tools().await.unwrap().of(ToolKind::Cli).iter().find(|t| t.id == CLI).unwrap().access.clone();
    assert_eq!(access.default, ToolMode::Allow);
    assert_eq!(access.projects.get("acme"), Some(&ToolMode::Allow));
    assert_eq!(access.agents.get("scripted"), Some(&ToolMode::Ask));
    assert_eq!(access.sessions.get(&session.id), Some(&ToolMode::Allow));
    // What the screen shows for the session: the agent's ask is stricter than the session's allow.
    let applies = effective_mode(
        access.default,
        access.projects.get("acme").copied(),
        access.agents.get("scripted").copied(),
        access.sessions.get(&session.id).copied(),
    );
    assert_eq!((applies.mode, applies.level), (ToolMode::Ask, AccessLevel::Agent));

    // FR-S14a: a session override names an existing conversation; an unknown one is a 404 and
    // changes nothing.
    let unknown = api.set_tool_access(ToolKind::Cli, CLI, &edit(AccessScope::Session, Some("no-such-session"), Some(ToolMode::Deny))).await;
    match unknown {
        Err(ApiError::Status { status: 404, .. }) => {}
        other => panic!("an unknown session is a 404: {other:?}"),
    }
    let after = api.tools().await.unwrap().of(ToolKind::Cli).iter().find(|t| t.id == CLI).unwrap().access.clone();
    assert_eq!(after, access, "the refused override changed nothing");

    // Resetting the session override removes it, so the project and agent decide again.
    api.set_tool_access(ToolKind::Cli, CLI, &edit(AccessScope::Session, Some(&session.id), None)).await.unwrap();
    let reset = api.tools().await.unwrap().of(ToolKind::Cli).iter().find(|t| t.id == CLI).unwrap().access.clone();
    assert!(!reset.sessions.contains_key(&session.id), "{reset:?}");
}
