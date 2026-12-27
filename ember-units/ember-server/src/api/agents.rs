//! The 에이전트 routes (SPEC FR-L20, FR-L20c to FR-L20e, FR-L17): per-harness settings, the
//! new-member defaults, profiles and the model list.
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | GET    | `/api/agents/settings` | → `{settings: {<agent>: {<stored keys>}}}` (FR-L20, FR-L20c) |
//! | PUT    | `/api/agents/{agent}/settings` | one or more of `{mem_limit_mb, shim, sandbox, default_profile, model, effort, mode}` → `{agent, <every key, null when unset>, applies: "next_session"}`; empty, unknown key or non-object 422, bad value 400, unknown agent or `scripted` 404 |
//! | GET    | `/api/agents/defaults` | → `{agent, model, effort, mode}` (new-member defaults, #481, #670) |
//! | PUT    | `/api/agents/defaults` | `{agent?, model?, effort?, mode?}` → `{agent, model, effort, mode}`; unknown field or non-object 422, bad value 400 |
//! | GET    | `/api/agents/profiles` | → `{profiles: [Profile]}` (FR-L20d) |
//! | PUT    | `/api/agents/profiles/{id}` | `ProfileBody` → `Profile`; shape 422, bad value 400, harness change of a default 409 |
//! | DELETE | `/api/agents/profiles/{id}` | → 204; unknown 404, a harness default 409 |
//! | GET    | `/api/agents/unreachable-proxies` | → `{profiles: [{id, name, proxy}]}`: the profiles whose model proxy does not answer (FR-U6) |
//! | GET    | `/api/agents/models` | → `{agents: [{agent, models: [{id, name, efforts, default_effort}], modes, error?}]}` (FR-L20e) |

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, put};
use axum::{Json, Router};
use rusqlite::TransactionBehavior;
use serde_json::{json, Value};

use super::{ApiError, ApiResult};
use crate::accounts::profiles::{self, Profile, ProfileBody};
use crate::agents::{catalog, AgentKind};
use crate::session::{
    Sessions, DEFAULT_AGENT_KEY, DEFAULT_EFFORT_KEY, DEFAULT_MODEL_KEY, DEFAULT_MODE_KEY,
    DEFAULT_PROFILE_KEY, EFFORT_LEVELS, HARNESS_SETTING_KEYS, MEM_LIMIT_KEY, MEM_LIMIT_MAX_MB,
    MEM_LIMIT_MIN_MB, MEM_LIMIT_RANGE_MESSAGE, SANDBOX_KEY, SHIM_KEY,
};
use crate::store::Store;

pub fn routes() -> Router<Arc<Sessions>> {
    Router::new()
        // `/api/agents/<word>` has three segments, `/api/agents/{agent}/settings` and
        // `/api/agents/profiles/{id}` four; the static `profiles` wins over `{agent}`.
        .route("/api/agents/settings", get(get_agent_settings))
        .route("/api/agents/defaults", get(get_agent_defaults).put(put_agent_defaults))
        .route("/api/agents/models", get(get_models))
        .route("/api/agents/profiles", get(list_profiles))
        .route("/api/agents/unreachable-proxies", get(unreachable_proxies))
        .route("/api/agents/profiles/{id}", put(put_profile).delete(delete_profile))
        .route("/api/agents/{agent}/settings", put(put_agent_settings))
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, m.into())
}

fn unprocessable(m: impl Into<String>) -> ApiError {
    ApiError(StatusCode::UNPROCESSABLE_ENTITY, m.into())
}

/// A string or `null`; `""` (after trimming) is `null`. Anything else is 400.
fn opt_str(v: &Value, field: &str) -> Result<Option<String>, ApiError> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
        _ => Err(bad(format!("{field} must be a string or null"))),
    }
}

fn valid_model(m: &str) -> bool {
    m.chars().count() <= 128 && !m.chars().any(char::is_control)
}

/// `GET /api/agents/settings`: the stored settings of every harness that has one (FR-L20c).
async fn get_agent_settings(State(s): State<Arc<Sessions>>) -> ApiResult<impl IntoResponse> {
    let mut harnesses: Vec<String> = Vec::new();
    for key in HARNESS_SETTING_KEYS {
        for (h, _) in s.store().harness_settings_with_key(key)? {
            if !harnesses.contains(&h) {
                harnesses.push(h);
            }
        }
    }
    let mut settings = serde_json::Map::new();
    for h in harnesses {
        // Rows of a harness that is gone (or the `_defaults` row) are not reported.
        let Some(kind) = AgentKind::parse(&h).filter(|k| !k.is_scripted()) else { continue };
        let stored = s.harness_settings(kind)?.stored_json();
        if !stored.is_empty() {
            settings.insert(h, Value::Object(stored));
        }
    }
    Ok(Json(json!({ "settings": settings })))
}

/// One validated change of `PUT /api/agents/{agent}/settings`.
enum Change {
    MemLimit(Option<u64>),
    Key(&'static str, Option<String>),
}

/// `PUT /api/agents/{agent}/settings` (FR-L20, FR-L20c). Every key is checked before any is
/// stored, so a refused body changes nothing. The values apply to agents started afterwards.
async fn put_agent_settings(
    State(s): State<Arc<Sessions>>,
    Path(agent): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<impl IntoResponse> {
    let kind = match AgentKind::parse(&agent) {
        Some(k) if !k.is_scripted() => k,
        _ => return Err(ApiError(StatusCode::NOT_FOUND, format!("unknown agent {agent}"))),
    };
    let obj = body.as_object().ok_or_else(|| unprocessable("body must be an object"))?;
    if let Some(k) = obj.keys().find(|k| !HARNESS_SETTING_KEYS.contains(&k.as_str())) {
        return Err(unprocessable(format!("unknown field {k}")));
    }
    if obj.is_empty() {
        return Err(unprocessable(format!("at least one of {} is needed", HARNESS_SETTING_KEYS.join(", "))));
    }
    let mut conn = s.store().conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(anyhow::Error::from)?;
    let mut changes = Vec::new();
    for key in HARNESS_SETTING_KEYS {
        let Some(v) = obj.get(key) else { continue };
        let change = match key {
            MEM_LIMIT_KEY => {
                let range = || bad(MEM_LIMIT_RANGE_MESSAGE);
                let limit = match v {
                    Value::Null => None,
                    v => Some(v.as_u64().ok_or_else(range)?),
                };
                if limit.is_some_and(|mb| mb != 0 && !(MEM_LIMIT_MIN_MB..=MEM_LIMIT_MAX_MB).contains(&mb)) {
                    return Err(range());
                }
                Change::MemLimit(limit)
            }
            SHIM_KEY | SANDBOX_KEY => {
                if key == SANDBOX_KEY && kind != AgentKind::Antigravity {
                    return Err(bad("sandbox is only for antigravity"));
                }
                let flag = match v {
                    Value::Null => None,
                    Value::Bool(b) => Some(b.to_string()),
                    _ => return Err(bad(format!("{key} must be true, false or null"))),
                };
                Change::Key(key, flag)
            }
            DEFAULT_PROFILE_KEY => {
                let id = opt_str(v, key)?;
                if let Some(id) = &id {
                    match profiles::get_from(&tx, id)? {
                        Some(p) if p.body.harness == kind.as_str() => {}
                        Some(_) => return Err(bad(format!("profile {id} is not a profile of {}", kind.as_str()))),
                        None => return Err(bad(format!("profile {id} does not exist"))),
                    }
                }
                Change::Key(DEFAULT_PROFILE_KEY, id)
            }
            DEFAULT_MODEL_KEY => {
                let m = opt_str(v, key)?;
                if m.as_deref().is_some_and(|m| !valid_model(m)) {
                    return Err(bad("invalid model"));
                }
                Change::Key(DEFAULT_MODEL_KEY, m)
            }
            DEFAULT_EFFORT_KEY => {
                let e = opt_str(v, key)?;
                if let Some(e) = &e {
                    if !EFFORT_LEVELS.contains(&e.as_str()) {
                        return Err(bad(format!("invalid effort {e}")));
                    }
                    if !catalog::takes_effort(kind) {
                        return Err(bad(format!("{} takes no effort", kind.as_str())));
                    }
                }
                Change::Key(DEFAULT_EFFORT_KEY, e)
            }
            DEFAULT_MODE_KEY => {
                let m = opt_str(v, key)?;
                if let Some(m) = &m {
                    if !catalog::supports_mode(kind, m) {
                        return Err(bad(format!("{} has no {m} mode", kind.as_str())));
                    }
                }
                Change::Key(DEFAULT_MODE_KEY, m)
            }
            _ => unreachable!("every key of HARNESS_SETTING_KEYS is handled"),
        };
        changes.push(change);
    }
    let mut mem_update = None;
    for change in changes {
        let (key, value) = match change {
            Change::MemLimit(limit) => {
                let limit = limit.filter(|mb| *mb > 0);
                mem_update = Some(limit);
                (MEM_LIMIT_KEY, limit.map(|mb| mb.to_string()))
            }
            Change::Key(key, value) => (key, value),
        };
        match value {
            Some(v) => Store::set_harness_setting_on(&tx, kind.as_str(), key, &v)?,
            None => Store::clear_harness_setting_on(&tx, kind.as_str(), key)?,
        }
    }
    tx.commit().map_err(anyhow::Error::from)?;
    if let Some(limit) = mem_update {
        // Keep the connection guard until the cache reflects the committed write, so
        // concurrent requests cannot apply their cached limits in reverse order.
        s.set_mem_limit_mb(kind, limit);
    }
    drop(conn);
    let mut answer = s.harness_settings(kind)?.to_json();
    tracing::info!(harness = kind.as_str(), keys = ?obj.keys().collect::<Vec<_>>(), "agent settings set");
    answer.insert("agent".into(), json!(kind.as_str()));
    answer.insert("applies".into(), json!("next_session"));
    Ok(Json(Value::Object(answer)))
}

/// `GET /api/agents/defaults`: the stored global new-member defaults (FR-L20, #481, #670).
async fn get_agent_defaults(State(s): State<Arc<Sessions>>) -> ApiResult<impl IntoResponse> {
    Ok(Json(s.agent_defaults()?))
}

/// `PUT /api/agents/defaults` with optional `agent`, `model`, `effort` and `mode` (FR-L20, #481, #670).
async fn put_agent_defaults(
    State(s): State<Arc<Sessions>>,
    Json(body): Json<Value>,
) -> ApiResult<impl IntoResponse> {
    let obj = body.as_object().ok_or_else(|| unprocessable("body must be an object"))?;
    const KNOWN_KEYS: &[&str] =
        &[DEFAULT_AGENT_KEY, DEFAULT_MODEL_KEY, DEFAULT_EFFORT_KEY, DEFAULT_MODE_KEY];
    if let Some(k) = obj.keys().find(|k| !KNOWN_KEYS.contains(&k.as_str())) {
        return Err(unprocessable(format!("unknown field {k}")));
    }

    let agent_patch = match obj.get(DEFAULT_AGENT_KEY) {
        None => None,
        Some(v) => {
            let parsed = opt_str(v, DEFAULT_AGENT_KEY)?;
            if let Some(ref a) = parsed {
                match AgentKind::parse(a) {
                    Some(k) if !k.is_scripted() => {}
                    _ => return Err(bad(format!("unknown agent {a}"))),
                }
            }
            Some(parsed)
        }
    };
    let model_patch = match obj.get(DEFAULT_MODEL_KEY) {
        None => None,
        Some(v) => {
            let parsed = opt_str(v, DEFAULT_MODEL_KEY)?;
            if parsed.as_deref().is_some_and(|m| !valid_model(m)) {
                return Err(bad("invalid model"));
            }
            Some(parsed)
        }
    };
    let effort_patch = match obj.get(DEFAULT_EFFORT_KEY) {
        None => None,
        Some(v) => {
            let parsed = opt_str(v, DEFAULT_EFFORT_KEY)?;
            if let Some(ref e) = parsed {
                if !EFFORT_LEVELS.contains(&e.as_str()) {
                    return Err(bad(format!("invalid effort {e}")));
                }
            }
            Some(parsed)
        }
    };
    let mode_patch = match obj.get(DEFAULT_MODE_KEY) {
        None => None,
        Some(v) => {
            let parsed = opt_str(v, DEFAULT_MODE_KEY)?;
            if let Some(ref m) = parsed {
                if !crate::projects::PERMISSION_MODES.contains(&m.as_str()) {
                    return Err(bad(format!("invalid mode {m}")));
                }
            }
            Some(parsed)
        }
    };

    if let Some(ref a) = agent_patch {
        s.set_agent_default_key(DEFAULT_AGENT_KEY, a.as_deref())?;
        if a.is_none() && model_patch.is_none() {
            s.set_agent_default_key(DEFAULT_MODEL_KEY, None)?;
        }
    }
    if let Some(ref m) = model_patch {
        s.set_agent_default_key(DEFAULT_MODEL_KEY, m.as_deref())?;
    }
    if let Some(ref e) = effort_patch {
        s.set_agent_default_key(DEFAULT_EFFORT_KEY, e.as_deref())?;
    }
    if let Some(ref m) = mode_patch {
        s.set_agent_default_key(DEFAULT_MODE_KEY, m.as_deref())?;
    }

    Ok(Json(s.agent_defaults()?))
}

/// `GET /api/agents/profiles` (FR-L20d).
async fn list_profiles(State(s): State<Arc<Sessions>>) -> ApiResult<impl IntoResponse> {
    Ok(Json(json!({ "profiles": profiles::list(s.store())? })))
}

/// How long a model proxy may take to answer before it counts as unreachable.
const PROXY_ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// `GET /api/agents/unreachable-proxies` (FR-U6): asks every profile's model proxy now, from this
/// computer, because the agents run here. Any answer counts, a refusal too: it says that something
/// serves the address. No key is sent.
async fn unreachable_proxies(State(s): State<Arc<Sessions>>) -> ApiResult<impl IntoResponse> {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PROXY_ANSWER_TIMEOUT)
        .build()
        .map_err(anyhow::Error::from)?;
    let mut asked = Vec::new();
    for p in profiles::list(s.store())? {
        let Some(proxy) = p.body.proxy else { continue };
        let request = http.get(proxy.trim()).send();
        asked.push((json!({ "id": p.id, "name": p.body.name, "proxy": proxy }), tokio::spawn(request)));
    }
    let mut down = Vec::new();
    for (profile, answer) in asked {
        let answer = answer.await.map_err(anyhow::Error::from)?;
        // A builder error is an address no agent can use either.
        if answer.is_err_and(|e| e.is_connect() || e.is_timeout() || e.is_builder()) {
            down.push(profile);
        }
    }
    Ok(Json(json!({ "profiles": down })))
}

/// `PUT /api/agents/profiles/{id}`: create or replace (FR-L20d). A profile that is some harness's
/// default keeps its harness (409 otherwise), so a default always names a profile of its harness.
async fn put_profile(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
    Json(body): Json<ProfileBody>,
) -> ApiResult<impl IntoResponse> {
    validate_profile_id(&id)?;
    let mut conn = s.store().conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(anyhow::Error::from)?;
    profiles::validate(&tx, &body).map_err(bad)?;
    let old = profiles::get_from(&tx, &id)?;
    if old.as_ref().is_some_and(|old| old.body.harness != body.harness) {
        let defaults = profiles::default_of_harnesses(&tx, &id)?;
        if !defaults.is_empty() {
            return Err(ApiError(
                StatusCode::CONFLICT,
                format!("profile {id} is the default of {}; it keeps its harness", defaults.join(", ")),
            ));
        }
    }
    let profile = Profile { id: id.clone(), body };
    profiles::put_into(&tx, &profile)?;
    profiles::drop_unused_key(&tx, old.as_ref())?;
    let stored = profiles::get_from(&tx, &id)?.ok_or_else(|| anyhow::anyhow!("profile {id} vanished"))?;
    tx.commit().map_err(anyhow::Error::from)?;
    tracing::info!(profile = %id, harness = %stored.body.harness, "profile stored");
    Ok(Json(stored))
}

/// `DELETE /api/agents/profiles/{id}` (FR-L20d). A harness's default cannot be deleted (FR-L17).
async fn delete_profile(
    State(s): State<Arc<Sessions>>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    validate_profile_id(&id)?;
    let mut conn = s.store().conn();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(anyhow::Error::from)?;
    let defaults = profiles::default_of_harnesses(&tx, &id)?;
    if !defaults.is_empty() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!("profile {id} is the default of {}", defaults.join(", ")),
        ));
    }
    let old = profiles::get_from(&tx, &id)?;
    if !profiles::delete_from(&tx, &id)? {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("profile {id} not found")));
    }
    profiles::drop_unused_key(&tx, old.as_ref())?;
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(StatusCode::NO_CONTENT)
}

fn validate_profile_id(id: &str) -> ApiResult<()> {
    if profiles::valid_id(id) {
        Ok(())
    } else {
        Err(bad("profile id must be 1 to 64 of A-Z, a-z, 0-9, - and _"))
    }
}

/// `GET /api/agents/models` (FR-L20e).
async fn get_models(State(s): State<Arc<Sessions>>) -> impl IntoResponse {
    Json(json!({ "agents": s.agent_models().await }))
}
