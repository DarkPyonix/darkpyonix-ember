//! Read the server's Tools catalogue and register command names for node work.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::mcp::{McpError, McpRegistry};
use crate::store::Store;

pub(crate) mod access;

use access::{AccessChange, AccessPolicy, ToolKind};

pub(crate) const MIGRATION: &str = "
CREATE TABLE tool_clis (
    id             TEXT PRIMARY KEY,
    name           TEXT NOT NULL,
    command        TEXT NOT NULL,
    server_path    TEXT,
    version        TEXT,
    kind_detail    TEXT NOT NULL DEFAULT 'cli' CHECK (kind_detail IN ('cli', 'skill')),
    UNIQUE (kind_detail, command)
);
";

#[derive(Clone)]
struct Tools {
    store: Arc<Store>,
    mcp: Arc<McpRegistry>,
}

/// What a row of the CLI & Skill kind is (FR-S18): a command on the server or an agent skill.
#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum KindDetail {
    #[default]
    Cli,
    Skill,
}

impl KindDetail {
    fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Skill => "skill",
        }
    }

    fn from_column(value: &str) -> Self {
        if value == "skill" {
            Self::Skill
        } else {
            Self::Cli
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RegisteredCli {
    #[serde(default)]
    kind_detail: KindDetail,
    id: String,
    name: String,
    command: String,
    server_path: Option<String>,
    version: Option<String>,
}

#[derive(Serialize)]
struct Integration {
    id: &'static str,
    name: &'static str,
    status_path: &'static str,
}

#[derive(Serialize)]
struct McpTool {
    id: String,
    name: String,
    command: String,
    transport: &'static str,
    enabled: bool,
    scope: String,
}

#[derive(Serialize)]
struct WithAccess<T> {
    #[serde(flatten)]
    entry: T,
    access: AccessPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Serialize)]
struct Catalogue {
    integrations: Vec<WithAccess<Integration>>,
    mcp_servers: Vec<WithAccess<McpTool>>,
    clis: Vec<WithAccess<RegisteredCli>>,
}

pub fn router(store: Arc<Store>, mcp: Arc<McpRegistry>) -> Router {
    Router::new()
        .route("/api/tools", get(catalogue))
        .route("/api/tools/clis", post(register_cli))
        .route("/api/tools/{kind}/{id}/access", put(update_access))
        .with_state(Tools { store, mcp })
}

fn error(status: StatusCode, code: &'static str, msg: &'static str) -> Response {
    (status, Json(json!({ "code": code, "error": msg }))).into_response()
}

fn storage_error(err: impl std::fmt::Display) -> Response {
    tracing::error!(%err, "Tools catalogue storage failed");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "Could not read or update the Tools catalogue",
    )
}

fn list_clis(store: &Store) -> rusqlite::Result<Vec<RegisteredCli>> {
    let conn = store.conn();
    let mut query = conn.prepare(
        "SELECT id, name, command, server_path, version, kind_detail FROM tool_clis ORDER BY id",
    )?;
    let rows = query.query_map([], |row| {
        Ok(RegisteredCli {
            kind_detail: KindDetail::from_column(&row.get::<_, String>(5)?),
            id: row.get(0)?,
            name: row.get(1)?,
            command: row.get(2)?,
            server_path: row.get(3)?,
            version: row.get(4)?,
        })
    })?;
    rows.collect()
}

async fn catalogue(State(tools): State<Tools>) -> Result<Json<Catalogue>, Response> {
    let clis = list_clis(&tools.store).map_err(storage_error)?;
    let mcp_entries = tools.mcp.list().map_err(storage_error)?;
    let conn = tools.store.conn();
    let with_access = |kind, id: &str| access::read(&conn, kind, id).map_err(storage_error);
    let mut mcp_servers = Vec::with_capacity(mcp_entries.len());
    for entry in mcp_entries {
        let policy = with_access(ToolKind::Mcp, &entry.id)?;
        mcp_servers.push(WithAccess {
            state: (!entry.enabled).then_some("off"),
            detail: Some(format!("stdio · {}", entry.command)),
            entry: McpTool {
                id: entry.id,
                name: entry.name,
                command: entry.command,
                transport: "stdio",
                enabled: entry.enabled,
                scope: entry.scope,
            },
            access: policy,
        });
    }
    let mut registered = Vec::with_capacity(clis.len());
    for cli in clis {
        let policy = with_access(ToolKind::Cli, &cli.id)?;
        let detail = match (&cli.version, &cli.server_path) {
            (Some(version), Some(path)) => Some(format!("{version} · {path}")),
            (Some(detail), None) | (None, Some(detail)) => Some(detail.clone()),
            (None, None) => None,
        };
        registered.push(WithAccess {
            entry: cli,
            access: policy,
            state: None,
            detail,
        });
    }
    Ok(Json(Catalogue {
        integrations: vec![WithAccess {
            entry: Integration {
                id: "github",
                name: "GitHub",
                status_path: "/api/integrations/github",
            },
            access: with_access(ToolKind::Integration, "github")?,
            state: None,
            detail: None,
        }],
        mcp_servers,
        clis: registered,
    }))
}

async fn update_access(
    State(tools): State<Tools>,
    Path((kind, id)): Path<(ToolKind, String)>,
    ext: axum::http::Extensions,
    Json(change): Json<AccessChange>,
) -> Result<Json<AccessPolicy>, Response> {
    if !change.valid() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Invalid Tools access subject",
        ));
    }
    let exists = match kind {
        ToolKind::Integration => id == "github",
        ToolKind::Mcp => match tools.mcp.get(&id) {
            Ok(_) => true,
            Err(McpError::NotFound(_)) => false,
            Err(err) => return Err(storage_error(err)),
        },
        ToolKind::Cli => tools
            .store
            .conn()
            .query_row("SELECT 1 FROM tool_clis WHERE id = ?1", [&id], |_| Ok(()))
            .optional()
            .map_err(storage_error)?
            .is_some(),
    };
    if !exists {
        return Err(error(StatusCode::NOT_FOUND, "not_found", "Tool not found"));
    }
    let actor = crate::editor_settings::caller_name(&ext);
    let policy = access::update(&tools.store, kind, &id, change, &actor).map_err(storage_error)?;
    if matches!(kind, ToolKind::Mcp) {
        // A call held for approval resolves at once when its mode is no longer ask (FR-S14).
        tools.mcp.access_changed();
    }
    Ok(Json(policy))
}

fn valid_cli(cli: &RegisteredCli) -> bool {
    fn text(s: &str, max_bytes: usize) -> bool {
        !s.trim().is_empty() && s.len() <= max_bytes && !s.chars().any(char::is_control)
    }
    fn identifier(s: &str, punctuation: &[u8]) -> bool {
        s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || punctuation.contains(&b))
    }
    identifier(&cli.id, b"-_")
        && identifier(&cli.command, b"-_.")
        && text(&cli.name, 128)
        && cli
            .server_path
            .as_ref()
            .is_none_or(|path| text(path, 1024) && std::path::Path::new(path).is_absolute())
        && cli
            .version
            .as_ref()
            .is_none_or(|version| text(version, 128))
        // A skill is a directory on the server (FR-S18), so it must name one.
        && (cli.kind_detail == KindDetail::Cli || cli.server_path.is_some())
}

async fn register_cli(
    State(tools): State<Tools>,
    Json(cli): Json<RegisteredCli>,
) -> Result<impl IntoResponse, Response> {
    if !valid_cli(&cli) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Invalid registered CLI metadata",
        ));
    }
    let inserted = tools
        .store
        .conn()
        .execute(
            "INSERT INTO tool_clis (id, name, command, server_path, version, kind_detail)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
            params![
                cli.id,
                cli.name,
                cli.command,
                cli.server_path,
                cli.version,
                cli.kind_detail.as_str()
            ],
        )
        .map_err(storage_error)?;
    if inserted == 0 {
        return Err(error(
            StatusCode::CONFLICT,
            "conflict",
            "This CLI id or command is already registered",
        ));
    }
    Ok((StatusCode::CREATED, Json(cli)))
}

/// Hand the session's agent the registered skills its access allows (FR-S18). A skill denied at
/// the project, the agent or the session is left out; one that asks is listed with the rule to
/// ask the person first. Each skill is named with its directory on the server.
pub fn install_skills(store: Arc<Store>, sessions: &crate::session::Sessions) {
    sessions.add_instructions_hook(Arc::new(move |rec| {
        let skills = match session_skills(&store, rec) {
            Ok(skills) => skills,
            // A broken catalogue must not stop the agent: log and start without skills.
            Err(err) => {
                tracing::warn!(session = %rec.id, %err, "skills unavailable for this start");
                return None;
            }
        };
        if skills.is_empty() {
            return None;
        }
        let mut text = String::from("Agent skills available in this session (read a skill's SKILL.md before using it):");
        for (name, path, ask) in skills {
            text.push_str(&format!("\n- {name}: {path}"));
            if ask {
                text.push_str(" (ask the person before using it)");
            }
        }
        Some(text)
    }));
}

fn session_skills(
    store: &Store,
    rec: &crate::store::SessionRecord,
) -> anyhow::Result<Vec<(String, String, bool)>> {
    let conn = store.conn();
    let mut query = conn.prepare(
        "SELECT id, name, server_path FROM tool_clis WHERE kind_detail = 'skill' ORDER BY id",
    )?;
    let rows = query
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut listed = Vec::new();
    for (id, name, path) in rows {
        let Some(path) = path else { continue };
        match access::read(&conn, ToolKind::Cli, &id)?.effective(&rec.project, rec.agent.as_str(), &rec.id) {
            access::AccessMode::Deny => {}
            access::AccessMode::Ask => listed.push((name, path, true)),
            access::AccessMode::Allow => listed.push((name, path, false)),
        }
    }
    Ok(listed)
}
