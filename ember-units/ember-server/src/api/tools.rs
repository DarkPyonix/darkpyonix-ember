//! Read the server's Tools catalogue and register command names for node work. A registered CLI
//! runs on the server when a node terminal calls it ([`server_cli`], SPEC `FR-X8`).

use std::collections::HashSet;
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

use super::integration_cards::{
    self, slack, Integration, Metrics, Provider, Provisioning, RegisteredIntegration,
};

pub(crate) mod access;
pub mod server_cli;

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

/// Existing CLI and skill rows have no installer-supplied recommendations.
pub(crate) const CLI_SKILL_RECOMMENDATIONS_MIGRATION: &str = "
ALTER TABLE tool_clis ADD COLUMN recommended_skills_json TEXT NOT NULL DEFAULT '[]';
";

#[derive(Clone)]
struct Tools {
    store: Arc<Store>,
    mcp: Arc<McpRegistry>,
    integrations: Arc<Provisioning>,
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
    #[serde(default)]
    recommended_skills: Vec<RecommendedSkill>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RecommendedSkill {
    id: String,
    name: String,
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
    router_with_integrations(
        store,
        mcp,
        Arc::new(Provisioning::from_json("{}").expect("default provider configuration")),
    )
}

/// The Tools router over provider connections that background tasks share: the Gmail weekly
/// summary (FR-S14g) and the Slack Socket Mode bridge (FR-S14c).
pub fn router_with_integrations(
    store: Arc<Store>,
    mcp: Arc<McpRegistry>,
    integrations: Arc<Provisioning>,
) -> Router {
    router_with_shared_integrations(store, mcp, Arc::new(provisioning))
}

/// As [`router_with_integrations`], sharing the provisioning with the Discord bridge (FR-L38a).
pub fn router_with_shared_integrations(
    store: Arc<Store>,
    mcp: Arc<McpRegistry>,
    provisioning: Arc<Provisioning>,
) -> Router {
    Router::new()
        .route("/api/tools", get(catalogue))
        .route("/api/tools/clis", post(register_cli))
        .route("/api/tools/integrations", post(register_integration))
        .route("/api/tools/integrations/{id}/metrics", get(integration_metrics))
        .route("/api/tools/{kind}/{id}/access", put(update_access))
        .with_state(Tools {
            store,
            mcp,
            integrations,
        })
}

/// A Tools API error: small enough to return in a `Result` (clippy::result_large_err), and turned
/// into the `{code, error}` JSON response only when the handler answers.
#[derive(Debug, Clone, Copy)]
struct ApiError {
    status: StatusCode,
    code: &'static str,
    msg: &'static str,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "code": self.code, "error": self.msg }))).into_response()
    }
}

fn error(status: StatusCode, code: &'static str, msg: &'static str) -> ApiError {
    ApiError { status, code, msg }
}

fn storage_error(err: impl std::fmt::Display) -> ApiError {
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
        "SELECT id, name, command, server_path, version, kind_detail, recommended_skills_json
         FROM tool_clis ORDER BY id",
    )?;
    let rows = query.query_map([], |row| {
        let recommendations: String = row.get(6)?;
        let recommended_skills = serde_json::from_str(&recommendations).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(err))
        })?;
        Ok(RegisteredCli {
            kind_detail: KindDetail::from_column(&row.get::<_, String>(5)?),
            id: row.get(0)?,
            name: row.get(1)?,
            command: row.get(2)?,
            server_path: row.get(3)?,
            version: row.get(4)?,
            recommended_skills,
        })
    })?;
    rows.collect()
}

async fn catalogue(State(tools): State<Tools>) -> Result<Json<Catalogue>, ApiError> {
    let clis = list_clis(&tools.store).map_err(storage_error)?;
    let mcp_entries = tools.mcp.list().map_err(storage_error)?;
    let conn = tools.store.conn();
    let with_access = |kind, id: &str| access::read(&conn, kind, id).map_err(storage_error);
    let mut mcp_servers = Vec::with_capacity(mcp_entries.len());
    for entry in mcp_entries {
        let policy = with_access(ToolKind::Mcp, &entry.id)?;
        let transport = entry.transport.as_str();
        let endpoint = entry.url.unwrap_or(entry.command);
        mcp_servers.push(WithAccess {
            state: (!entry.enabled).then_some("off"),
            detail: Some(format!("{transport} · {endpoint}")),
            entry: McpTool {
                id: entry.id,
                name: entry.name,
                command: endpoint,
                transport,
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
    let entries = integration_cards::list(&conn).map_err(storage_error)?;
    let mut integrations = Vec::with_capacity(entries.len() + 1);
    for entry in std::iter::once(Integration::github())
        .chain(entries.into_iter().map(RegisteredIntegration::into_public))
    {
        integrations.push(WithAccess {
            access: with_access(ToolKind::Integration, &entry.id)?,
            entry,
            state: None,
            detail: None,
        });
    }
    Ok(Json(Catalogue {
        integrations,
        mcp_servers,
        clis: registered,
    }))
}

async fn register_integration(
    State(tools): State<Tools>,
    Json(mut entry): Json<RegisteredIntegration>,
) -> Result<impl IntoResponse, ApiError> {
    if !entry.validate() || !tools.integrations.contains(&entry.connection, entry.provider) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Invalid integration or unknown provider connection",
        ));
    }
    if entry.id == "github" || !entry.insert(&tools.store.conn()).map_err(storage_error)? {
        return Err(error(
            StatusCode::CONFLICT,
            "conflict",
            "Integration ID or connection already registered",
        ));
    }
    Ok((StatusCode::CREATED, Json(entry.into_public())))
}

async fn integration_metrics(
    State(tools): State<Tools>,
    Path(id): Path<String>,
) -> Result<Json<Metrics>, ApiError> {
    // Read before the store lock below is taken: the preferences read the store themselves. The
    // owner's time zone bounds the Slack counts (last 7 days, FR-S14c) and the Gmail summary
    // schedule (FR-S14g).
    let time_zone = crate::owner::preferences::effective(&tools.store).time_zone;
    let now = chrono::Utc::now();
    let since = slack::window_start(now, time_zone);
    let (entry, activity, summary) = {
        let conn = tools.store.conn();
        let entry = integration_cards::get(&conn, &id)
            .map_err(storage_error)?
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found", "Integration not found"))?;
        // Ember's own record of what it did through this connection (FR-S14c).
        let activity = match entry.provider {
            Provider::Slack => Some(slack::activity(&conn, &entry.connection, since).map_err(storage_error)?),
            _ => None,
        };
        let summary = tools.integrations.summary_card(&conn, &entry, time_zone, now).map_err(storage_error)?;
        (entry, activity, summary)
    };
    let metrics = tools.integrations.metrics(entry).await.with_summary(summary);
    Ok(Json(match activity {
        Some(activity) => metrics.with_slack_activity(activity),
        None => metrics,
    }))
}

async fn update_access(
    State(tools): State<Tools>,
    Path((kind, id)): Path<(ToolKind, String)>,
    ext: axum::http::Extensions,
    Json(change): Json<AccessChange>,
) -> Result<Json<AccessPolicy>, ApiError> {
    if !change.valid() {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Invalid Tools access subject",
        ));
    }
    let exists = match kind {
        ToolKind::Integration => {
            id == "github"
                || integration_cards::get(&tools.store.conn(), &id)
                    .map_err(storage_error)?
                    .is_some()
        }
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
    let policy = access::update(&tools.store, kind, &id, change, &actor)
        .map_err(storage_error)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "not_found", "Session not found"))?;
    if matches!(kind, ToolKind::Mcp | ToolKind::Cli) {
        // A call held for approval resolves at once when its mode is no longer ask (FR-S14, FR-S18).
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
    let mut recommendation_ids = HashSet::new();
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
        && (cli.kind_detail == KindDetail::Cli || cli.recommended_skills.is_empty())
        && cli.recommended_skills.len() <= 64
        && cli.recommended_skills.iter().all(|skill| {
            identifier(&skill.id, b"-_")
                && text(&skill.name, 128)
                && recommendation_ids.insert(skill.id.as_str())
        })
}

async fn register_cli(
    State(tools): State<Tools>,
    Json(cli): Json<RegisteredCli>,
) -> Result<impl IntoResponse, ApiError> {
    if !valid_cli(&cli) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Invalid registered CLI metadata",
        ));
    }
    let recommendations = serde_json::to_string(&cli.recommended_skills).map_err(storage_error)?;
    let inserted = tools
        .store
        .conn()
        .execute(
            "INSERT INTO tool_clis (id, name, command, server_path, version, kind_detail, recommended_skills_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT DO NOTHING",
            params![
                cli.id,
                cli.name,
                cli.command,
                cli.server_path,
                cli.version,
                cli.kind_detail.as_str(),
                recommendations,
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
