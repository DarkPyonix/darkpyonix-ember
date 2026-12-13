use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use ember_server::{
    api::tools,
    mcp::{McpRegistry, NewMcp},
    store::Store,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn request(app: &Router, method: Method, uri: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()));
    (status, value)
}

#[tokio::test]
async fn fr_s14_lists_existing_tools_by_kind_without_secrets_and_reopens_registered_clis() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let server_path = dir.path().join("gh");
    {
        let store = Arc::new(Store::open(&db).unwrap());
        let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
        let secret = "must-not-appear-in-the-tools-catalogue";
        mcp.add(
            serde_json::from_value::<NewMcp>(json!({
                "name": "example", "command": "mcp-example",
                "args": [secret], "env": {"EXAMPLE_TOKEN": secret}
            }))
            .unwrap(),
        )
        .unwrap();
        let app = tools::router(store, mcp);
        let (status, _) = request(
            &app,
            Method::POST,
            "/api/tools/clis",
            json!({
                "id": "github-cli", "name": "GitHub CLI", "command": "gh",
                "server_path": server_path.to_str().unwrap()
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let store = Arc::new(Store::open(&db).unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let app = tools::router(store, mcp);
    let (status, catalogue) = request(&app, Method::GET, "/api/tools", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(catalogue["integrations"][0]["id"], "github");
    assert_eq!(catalogue["mcp_servers"][0]["command"], "mcp-example");
    assert_eq!(catalogue["mcp_servers"][0]["transport"], "stdio");
    assert_eq!(catalogue["mcp_servers"][0]["detail"], "stdio · mcp-example");
    assert_eq!(catalogue["mcp_servers"][0]["access"]["default"], "allow");
    assert_eq!(catalogue["clis"][0]["command"], "gh");
    assert!(catalogue["clis"][0].get("node_override").is_none());
    assert_eq!(
        catalogue["clis"][0]["detail"],
        server_path.to_str().unwrap()
    );
    assert_eq!(catalogue["clis"][0]["access"]["default"], "ask");
    assert!(!catalogue
        .to_string()
        .contains("must-not-appear-in-the-tools-catalogue"));
}

#[tokio::test]
async fn fr_s14b_catalogue_shows_the_registered_http_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let app = || {
        let store = Arc::new(Store::open(&db).unwrap());
        let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
        tools::router(store, mcp.clone()).merge(ember_server::mcp::api::router(mcp))
    };
    let before_restart = app();
    let url = "https://mcp.example.com/mcp";
    let (status, registered) = request(
        &before_restart,
        Method::POST,
        "/api/mcp",
        json!({"name": "remote-tool", "transport": "http", "url": url}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = registered["id"].as_str().unwrap();
    let updated_url = "https://mcp.example.com/tools";
    let (status, _) = request(
        &before_restart,
        Method::PATCH,
        &format!("/api/mcp/{id}"),
        json!({"url": updated_url}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    drop(before_restart);

    let (status, catalogue) = request(&app(), Method::GET, "/api/tools", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let entry = &catalogue["mcp_servers"][0];
    assert_eq!(entry["id"], registered["id"]);
    assert_eq!(entry["transport"], "http");
    assert_eq!(entry["command"], updated_url);
    assert!(entry.get("credential").is_none());
}

#[tokio::test]
async fn fr_s14_cli_registration_requires_unique_names_and_a_server_install() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let app = tools::router(store, mcp);
    let body = json!({"id": "git", "name": "Git", "command": "/server/git"});
    assert_eq!(
        request(&app, Method::POST, "/api/tools/clis", body).await.0,
        StatusCode::BAD_REQUEST
    );
    let body = json!({"id": "git", "name": "Git", "command": "git"});
    assert_eq!(
        request(&app, Method::POST, "/api/tools/clis", body.clone())
            .await
            .0,
        StatusCode::CREATED
    );
    assert_eq!(
        request(&app, Method::POST, "/api/tools/clis", body).await.0,
        StatusCode::CONFLICT
    );
    for (body, expected) in [
        (
            json!({"id": "other-git", "name": "Other Git", "command": "git"}),
            StatusCode::CONFLICT,
        ),
        (
            json!({"id": "gh", "name": "GitHub CLI", "command": "gh", "server_path": "./gh"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"id": "gh", "name": "GitHub CLI", "command": "gh", "node_override": "NODE_GH"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        assert_eq!(
            request(&app, Method::POST, "/api/tools/clis", body).await.0,
            expected
        );
    }
}

#[tokio::test]
async fn fr_s14_records_access_changes_from_the_authenticated_owner() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let store = Arc::new(Store::open(&db).unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let session = store.create_session("alpha", ember_server::agents::AgentKind::Scripted,
        dir.path().to_str().unwrap(), None, "Tools").unwrap().id;
    let app = tools::router(store, mcp).layer(axum::Extension(ember_server::owner::OwnerCaller {
        name: "Tools operator".into(),
    }));
    let (status, policy) = request(
        &app,
        Method::PUT,
        "/api/tools/integrations/github/access",
        json!({"scope": "project", "id": "alpha", "mode": "deny"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(policy["projects"]["alpha"], "deny");
    let (_, catalogue) = request(&app, Method::GET, "/api/tools", Value::Null).await;
    assert_eq!(catalogue["integrations"][0]["access"], policy);

    let conn = rusqlite::Connection::open(db).unwrap();
    let (actor, before, after): (String, String, String) = conn
        .query_row(
            "SELECT actor, before_json, after_json FROM tool_access_audit WHERE tool_id = 'github'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(actor, "Tools operator");
    assert!(serde_json::from_str::<Value>(&before).unwrap()["projects"]["alpha"].is_null());
    assert_eq!(serde_json::from_str::<Value>(&after).unwrap(), policy);

    let uri = "/api/tools/integrations/github/access";
    assert_eq!(
        request(
            &app,
            Method::PUT,
            uri,
            json!({"scope": "project", "id": "alpha"})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY,
    );
    assert_eq!(
        request(
            &app,
            Method::PUT,
            uri,
            json!({"scope": "default", "mode": null})
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY,
    );
    let (status, policy) = request(
        &app,
        Method::PUT,
        uri,
        json!({"scope": "project", "id": "alpha", "mode": null}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(policy["projects"], json!({}));
    assert_eq!(policy["default"], "ask");

    for mode in [json!("deny"), Value::Null] {
        let (status, policy) = request(
            &app,
            Method::PUT,
            uri,
            json!({"scope": "session", "id": session, "mode": mode}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(policy["sessions"][session.as_str()], mode);
    }
}

#[tokio::test]
async fn fr_s14a_unknown_session_overrides_leave_policy_and_audit_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let store = Arc::new(Store::open(&db).unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let app = tools::router(store, mcp).layer(axum::Extension(ember_server::owner::OwnerCaller {
        name: "Tools operator".into(),
    }));
    let (_, before) = request(&app, Method::GET, "/api/tools", Value::Null).await;
    for mode in [json!("deny"), Value::Null] {
        let (status, body) = request(
            &app,
            Method::PUT,
            "/api/tools/integrations/github/access",
            json!({"scope": "session", "id": "missing-session", "mode": mode}),
        ).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["code"], "not_found");
    }
    let (_, after) = request(&app, Method::GET, "/api/tools", Value::Null).await;
    assert_eq!(after, before);
    let conn = rusqlite::Connection::open(db).unwrap();
    let count: u32 = conn.query_row("SELECT count(*) FROM tool_access_audit", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn fr_s14_every_scoped_mcp_server_starts_behind_the_gateway_whatever_its_mode() {
    use async_trait::async_trait;
    use ember_server::agents::{
        scripted::ScriptedAdapter, AgentAdapter, AgentKind, AgentRun, Detected, StartRequest,
    };
    use ember_server::events::AgentEvent;
    use ember_server::session::{NewSession, Sessions};
    use tokio::sync::mpsc;

    struct Recording(AgentKind, mpsc::UnboundedSender<StartRequest>);
    #[async_trait]
    impl AgentAdapter for Recording {
        fn kind(&self) -> AgentKind {
            self.0
        }

        async fn detect(&self) -> Detected {
            ScriptedAdapter.detect().await
        }

        async fn start(
            &self,
            req: StartRequest,
            events: mpsc::Sender<AgentEvent>,
        ) -> anyhow::Result<Box<dyn AgentRun>> {
            self.1.send(req.clone()).unwrap();
            ScriptedAdapter.start(req, events).await
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let entry = mcp
        .add(
            serde_json::from_value::<NewMcp>(json!({"name": "tool", "command": "mcp-tool"}))
                .unwrap(),
        )
        .unwrap();
    let (seen, mut starts) = mpsc::unbounded_channel();
    let sessions = Sessions::new(
        store.clone(),
        vec![
            Arc::new(Recording(AgentKind::Scripted, seen.clone())),
            Arc::new(Recording(AgentKind::Codex, seen)),
        ],
    );
    // What the A2A start hook gives every agent, and the gateway needs (FR-S14).
    sessions.add_start_hook(Arc::new(|_| {
        vec![
            ("EMBER_A2A_BIN".to_string(), "/opt/ember/ember-a2a".to_string()),
            ("EMBER_URL".to_string(), "http://127.0.0.1:8740".to_string()),
            ("EMBER_RUNTIME_TOKEN".to_string(), "runtime-token".to_string()),
        ]
    }));
    mcp.install(&sessions);
    let app = tools::router(store, mcp.clone());
    let uri = format!("/api/tools/mcp_servers/{}/access", entry.id);
    let start = |project: &str, agent| {
        sessions
            .create(NewSession { chat_mode: ember_server::store::ChatMode::Agent,
                project: project.into(),
                agent,
                cwd: dir.path().to_path_buf(),
                model: None,
                title: "Tools".into(),
            })
            .unwrap()
            .id
    };

    // No level set and no stored policy: the MCP default (allow) applies. The agent gets the
    // server under its own name, behind the Ember MCP gateway.
    let id = start("alpha", AgentKind::Scripted);
    sessions.send(&id, "hi").await.unwrap();
    let req = starts.try_recv().unwrap();
    assert_eq!(req.mcp_servers.len(), 1);
    assert_eq!(req.mcp_servers[0].name, "tool");
    assert_eq!(req.mcp_servers[0].command, "/opt/ember/ember-a2a");
    assert_eq!(req.mcp_servers[0].args, ["mcp", "gateway", entry.id.as_str(), "--", "mcp-tool"]);

    for policy in [
        json!({"scope": "default", "mode": "ask"}),
        json!({"scope": "project", "id": "alpha", "mode": "allow"}),
        json!({"scope": "project", "id": "beta", "mode": "deny"}),
        json!({"scope": "agent", "id": "scripted", "mode": "allow"}),
        json!({"scope": "agent", "id": "codex", "mode": "ask"}),
    ] {
        assert_eq!(
            request(&app, Method::PUT, &uri, policy).await.0,
            StatusCode::OK
        );
    }

    // Every mode attaches the server behind the gateway, which applies the mode at each call
    // (`tests/fr_s14_mcp_gateway.rs`), so a later change, deny to allow included, needs no restart.
    for (project, agent, mode) in [
        ("alpha", AgentKind::Scripted, "allow"),
        ("beta", AgentKind::Scripted, "allow"),
        ("alpha", AgentKind::Codex, "allow"),
        ("alpha", AgentKind::Scripted, "deny"),
        ("alpha", AgentKind::Scripted, "ask"),
    ] {
        let id = start(project, agent);
        let (status, policy) = request(
            &app,
            Method::PUT,
            &uri,
            json!({"scope": "session", "id": id.as_str(), "mode": mode}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(policy["sessions"][id.as_str()], mode);
        assert_eq!(policy["agents"]["scripted"], "allow");
        sessions.send(&id, "hi").await.unwrap();
        let req = starts.try_recv().unwrap();
        assert_eq!(req.mcp_servers.len(), 1, "{project} {agent:?} {mode}");
        assert_eq!(req.mcp_servers[0].command, "/opt/ember/ember-a2a");
        assert_eq!(req.allowed_tools, ["mcp__tool__*"], "Ember decides each call, the harness does not ask again");
    }

    // A server out of the session's scope is not attached.
    mcp.update(&entry.id, serde_json::from_value(json!({"scope": "project:other"})).unwrap()).unwrap();
    let id = start("alpha", AgentKind::Scripted);
    sessions.send(&id, "hi").await.unwrap();
    assert!(starts.try_recv().unwrap().mcp_servers.is_empty());
}

#[tokio::test]
async fn fr_s18_skills_share_the_cli_kind_with_access_and_a_denied_skill_is_absent_from_a_session() {
    use async_trait::async_trait;
    use ember_server::agents::{
        scripted::ScriptedAdapter, AgentAdapter, AgentKind, AgentRun, Detected, StartRequest,
    };
    use ember_server::events::AgentEvent;
    use ember_server::session::{NewSession, Sessions};
    use tokio::sync::mpsc;

    struct Recording(mpsc::UnboundedSender<StartRequest>);
    #[async_trait]
    impl AgentAdapter for Recording {
        fn kind(&self) -> AgentKind {
            AgentKind::Scripted
        }

        async fn detect(&self) -> Detected {
            ScriptedAdapter.detect().await
        }

        async fn start(
            &self,
            req: StartRequest,
            events: mpsc::Sender<AgentEvent>,
        ) -> anyhow::Result<Box<dyn AgentRun>> {
            self.0.send(req.clone()).unwrap();
            ScriptedAdapter.start(req, events).await
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let app = tools::router(store.clone(), mcp);
    let gh = json!({"id": "gh", "name": "GitHub CLI", "command": "gh"});
    let skill_dir = dir.path().join("pdf");
    let pdf = json!({
        "id": "pdf-skill", "name": "PDF", "command": "pdf", "kind_detail": "skill",
        "server_path": skill_dir.to_str().unwrap()
    });
    let other = json!({"id": "gh-skill", "name": "GitHub skill", "command": "gh", "kind_detail": "skill", "server_path": dir.path().join("gh-skill").to_str().unwrap()});
    for body in [gh, pdf, other] {
        assert_eq!(
            request(&app, Method::POST, "/api/tools/clis", body).await.0,
            StatusCode::CREATED
        );
    }
    // A skill is a directory on the server, so it needs its path.
    let no_path = json!({"id": "y", "name": "Y", "command": "y", "kind_detail": "skill"});
    assert_eq!(
        request(&app, Method::POST, "/api/tools/clis", no_path).await.0,
        StatusCode::BAD_REQUEST
    );
    let bad = json!({"id": "x", "name": "X", "command": "x", "kind_detail": "plugin"});
    assert_eq!(
        request(&app, Method::POST, "/api/tools/clis", bad).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // One kind lists both; a CLI is a "cli" unless said otherwise, and each has its access.
    let (_, catalogue) = request(&app, Method::GET, "/api/tools", Value::Null).await;
    let rows = catalogue["clis"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let row = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(row("gh")["kind_detail"], "cli");
    assert_eq!(row("pdf-skill")["kind_detail"], "skill");
    assert_eq!(row("pdf-skill")["access"]["default"], "ask");

    // Access is set like a CLI's, at the same three levels.
    let uri = "/api/tools/clis/pdf-skill/access";
    let (status, policy) = request(
        &app,
        Method::PUT,
        uri,
        json!({"scope": "project", "id": "beta", "mode": "deny"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(policy["projects"]["beta"], "deny");

    let (seen, mut starts) = mpsc::unbounded_channel();
    let sessions = Sessions::new(store.clone(), vec![Arc::new(Recording(seen))]);
    ember_server::skills::install(store, &sessions, dir.path().join("runtime"));
    let instructions_of = |project: &str| {
        let id = sessions
            .create(NewSession { chat_mode: ember_server::store::ChatMode::Agent,
                project: project.into(),
                agent: AgentKind::Scripted,
                cwd: dir.path().to_path_buf(),
                model: None,
                title: "Skills".into(),
            })
            .unwrap()
            .id;
        (id, project.to_string())
    };
    let (alpha, _) = instructions_of("alpha");
    sessions.send(&alpha, "hi").await.unwrap();
    let alpha = starts.try_recv().unwrap().instructions.unwrap_or_default();
    let (beta, _) = instructions_of("beta");
    sessions.send(&beta, "hi").await.unwrap();
    let beta = starts.try_recv().unwrap().instructions.unwrap_or_default();
    let path = skill_dir.to_str().unwrap();
    assert!(alpha.contains(path), "{alpha}");
    assert!(!beta.contains(path), "{beta}");
    // A CLI is not a skill: it is never listed among the session's skills.
    assert!(!alpha.contains("GitHub CLI"), "{alpha}");
}

#[tokio::test]
async fn fr_s18a_catalogue_keeps_cli_recommendations_and_skill_access_after_reopen() {
    use ember_server::agents::AgentKind;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ember.db");
    let open = || {
        let store = Arc::new(Store::open(&db).unwrap());
        let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
        let app = tools::router(store.clone(), mcp).layer(axum::Extension(
            ember_server::owner::OwnerCaller {
                name: "Tools operator".into(),
            },
        ));
        (app, store)
    };
    let (app, store) = open();
    let session = store
        .create_session(
            "alpha",
            AgentKind::Scripted,
            dir.path().to_str().unwrap(),
            None,
            "Tools",
        )
        .unwrap()
        .id;
    let register = "/api/tools/clis";
    let suggested = json!([
        {"id": "review-skill", "name": "Review"},
        {"id": "release-skill", "name": "Release notes"}
    ]);
    let cli =
        json!({"id": "gh", "name": "GitHub CLI", "command": "gh", "recommended_skills": suggested});
    let skill = json!({
        "id": "review-skill", "name": "Review", "command": "gh", "kind_detail": "skill",
        "server_path": dir.path().to_str().unwrap()
    });

    let (status, installed) = request(&app, Method::POST, register, cli).await;
    assert_eq!(status, StatusCode::CREATED, "{installed}");
    assert_eq!(installed["recommended_skills"], suggested);
    assert_eq!(
        request(&app, Method::POST, register, skill).await.0,
        StatusCode::CREATED
    );

    for (tool, mode) in [("gh", "deny"), ("review-skill", "allow")] {
        let (status, _) = request(
            &app,
            Method::PUT,
            &format!("{register}/{tool}/access"),
            json!({"scope": "session", "id": session, "mode": mode}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    drop((app, store));
    let (app, _) = open();
    let (status, listing) = request(&app, Method::GET, "/api/tools", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let rows = listing["clis"].as_array().unwrap();
    let cli = rows.iter().find(|row| row["id"] == "gh").unwrap();
    let skill = rows.iter().find(|row| row["id"] == "review-skill").unwrap();
    assert_eq!(cli["kind_detail"], "cli");
    assert_eq!(cli["recommended_skills"], suggested);
    assert_eq!(cli["access"]["sessions"][session.as_str()], "deny");
    assert_eq!(skill["kind_detail"], "skill");
    assert_eq!(skill["recommended_skills"], json!([]));
    assert_eq!(skill["access"]["sessions"][session.as_str()], "allow");
    assert_eq!(rows.len(), 2, "a recommendation must not register a skill");
}

#[tokio::test]
async fn fr_s18b_recommendation_grants_no_access() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let app = tools::router(store, mcp).layer(axum::Extension(ember_server::owner::OwnerCaller {
        name: "Tools operator".into(),
    }));
    let register = "/api/tools/clis";
    let cli = json!({"id": "gh", "name": "GitHub CLI", "command": "gh",
        "recommended_skills": [{"id": "pr-review", "name": "PR review"}]});
    assert_eq!(request(&app, Method::POST, register, cli).await.0, StatusCode::CREATED);
    let access_of = |listing: &Value, id: &str| {
        listing["clis"].as_array().unwrap().iter().find(|row| row["id"] == id).map(|row| row["access"].clone())
    };
    let unset = |default: &str| json!({"default": default, "projects": {}, "agents": {}, "sessions": {}});

    // The recommendation registers nothing and sets no mode anywhere.
    let (_, listing) = request(&app, Method::GET, "/api/tools", Value::Null).await;
    assert_eq!(listing["clis"].as_array().unwrap().len(), 1, "{listing}");
    assert_eq!(access_of(&listing, "gh"), Some(unset("ask")));
    assert_eq!(access_of(&listing, "pr-review"), None);

    // Registered as the client's 스킬 등록 sends it (the recommendation's id as id and command),
    // the skill starts from its own default, and the CLI's access is unchanged.
    let skill = json!({"id": "pr-review", "name": "PR review", "command": "pr-review", "kind_detail": "skill",
        "server_path": dir.path().to_str().unwrap()});
    assert_eq!(request(&app, Method::POST, register, skill).await.0, StatusCode::CREATED);
    let (_, listing) = request(&app, Method::GET, "/api/tools", Value::Null).await;
    assert_eq!(access_of(&listing, "pr-review"), Some(unset("ask")));
    assert_eq!(access_of(&listing, "gh"), Some(unset("ask")));
}

#[tokio::test]
async fn fr_s18a_registration_rejects_invalid_or_duplicate_skill_recommendations() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mcp = McpRegistry::open(store.clone(), dir.path()).unwrap();
    let app = tools::router(store, mcp);
    let suggested = json!({"id": "review", "name": "Review"});
    for (kind, recommendations) in [
        ("skill", json!([suggested])),
        ("cli", json!([{"id": "../review", "name": "Review"}])),
        ("cli", json!([{"id": "review", "name": " "}])),
        ("cli", json!([suggested, suggested])),
    ] {
        let (status, body) = request(
            &app,
            Method::POST,
            "/api/tools/clis",
            json!({
                "id": "test", "name": "Test", "command": "test", "kind_detail": kind,
                "server_path": dir.path().to_str().unwrap(), "recommended_skills": recommendations
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (_, catalogue) = request(&app, Method::GET, "/api/tools", Value::Null).await;
    assert_eq!(catalogue["clis"], json!([]));
}
