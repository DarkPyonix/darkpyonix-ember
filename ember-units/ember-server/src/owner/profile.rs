//! The owner profile (SPEC `FR-S20`; INTENT D69, #1445): the one name the server shows its
//! owner by, beside the owner key.
//!
//! | Method | Path | Body | Answer |
//! | ------ | ---- | ---- | ------ |
//! | GET | `/api/owner/profile` | none | `{"name": <string or null>, "source": <"set", "hub" or null>}` |
//! | PUT | `/api/owner/profile` (owner) | `{"name"}` | the saved profile; 400 `invalid_name` |
//! | DELETE | `/api/owner/profile` (owner) | none | the profile after a set name is removed |
//!
//! **Where the name comes from.** A person sets it (`set`), or it is the GitHub login of the hub
//! account this server is linked to (`hub`). [`note_hub_login`] is called each time the hub
//! confirms the registration; it never replaces a set name. The OS account name is never read,
//! and a fresh server that is not linked has no name.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::store::Store;

/// Store migration: the profile is one row.
pub const MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS owner_profile (
    id     INTEGER PRIMARY KEY CHECK (id = 1),
    name   TEXT NOT NULL,
    source TEXT NOT NULL
);
";

/// The longest name, in characters.
pub const NAME_MAX_CHARS: usize = 64;

/// Where a name came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// A person set it (`PUT /api/owner/profile`).
    Set,
    /// The GitHub login of the hub account this server is linked to.
    Hub,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::Set => "set",
            Source::Hub => "hub",
        }
    }

    fn parse(s: &str) -> Option<Source> {
        match s {
            "set" => Some(Source::Set),
            "hub" => Some(Source::Hub),
            _ => None,
        }
    }
}

/// The profile as the route answers it: both fields `null` while the server has no name.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OwnerProfile {
    pub name: Option<String>,
    pub source: Option<Source>,
}

/// Why a name is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    Empty,
    TooLong,
    Control,
}

impl NameError {
    pub fn message(self) -> &'static str {
        match self {
            NameError::Empty => "the name is empty",
            NameError::TooLong => "the name is longer than 64 characters",
            NameError::Control => "the name has a control character",
        }
    }
}

/// `name` trimmed, when it is 1 to [`NAME_MAX_CHARS`] characters with no control character.
pub fn valid_name(name: &str) -> Result<String, NameError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(NameError::Empty);
    }
    if name.chars().any(char::is_control) {
        return Err(NameError::Control);
    }
    if name.chars().count() > NAME_MAX_CHARS {
        return Err(NameError::TooLong);
    }
    Ok(name.to_string())
}

/// The stored profile; the default (no name) when there is no row.
pub fn load(store: &Store) -> anyhow::Result<OwnerProfile> {
    let row: Option<(String, String)> = store
        .conn()
        .query_row("SELECT name, source FROM owner_profile WHERE id = 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(match row {
        Some((name, source)) => OwnerProfile { name: Some(name), source: Source::parse(&source) },
        None => OwnerProfile::default(),
    })
}

fn save(store: &Store, name: &str, source: Source) -> anyhow::Result<()> {
    store.conn().execute(
        "INSERT INTO owner_profile (id, name, source) VALUES (1, ?1, ?2)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, source = excluded.source",
        params![name, source.as_str()],
    )?;
    Ok(())
}

/// Sets the name a person chose. `Err` holds why the name is refused.
pub fn set_name(store: &Store, name: &str) -> anyhow::Result<Result<OwnerProfile, NameError>> {
    let name = match valid_name(name) {
        Ok(n) => n,
        Err(e) => return Ok(Err(e)),
    };
    save(store, &name, Source::Set)?;
    Ok(Ok(load(store)?))
}

/// Removes a name a person set. A `hub` name stays: it is the account's, not a person's entry.
pub fn clear_set_name(store: &Store) -> anyhow::Result<OwnerProfile> {
    store.conn().execute("DELETE FROM owner_profile WHERE id = 1 AND source = 'set'", [])?;
    load(store)
}

/// The hub confirmed this server's registration for the account with `login`: the login becomes
/// the name unless a person set one. A login the hub sends that is not a valid name is ignored.
pub fn note_hub_login(store: &Store, login: &str) -> anyhow::Result<()> {
    let Ok(login) = valid_name(login) else { return Ok(()) };
    if load(store)?.source == Some(Source::Set) {
        return Ok(());
    }
    save(store, &login, Source::Hub)
}

// ---------------------------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------------------------

pub fn router(store: Arc<Store>) -> Router {
    Router::new()
        .route("/api/owner/profile", get(get_profile).put(put_profile).delete(delete_profile))
        .with_state(store)
}

fn internal(e: anyhow::Error) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": format!("{e:#}") }))).into_response()
}

async fn get_profile(State(store): State<Arc<Store>>) -> Response {
    match load(&store) {
        Ok(p) => Json(p).into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct PutBody {
    name: String,
}

async fn put_profile(State(store): State<Arc<Store>>, Json(body): Json<PutBody>) -> Response {
    match set_name(&store, &body.name) {
        Ok(Ok(p)) => Json(p).into_response(),
        Ok(Err(e)) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "code": "invalid_name", "error": e.message() }))).into_response()
        }
        Err(e) => internal(e),
    }
}

async fn delete_profile(State(store): State<Arc<Store>>) -> Response {
    match clear_set_name(&store) {
        Ok(p) => Json(p).into_response(),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner::{Claimant, Owner, Presence, OWNER_HEADER};
    use axum::body::Body;
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    fn store() -> Arc<Store> {
        Arc::new(Store::open_in_memory().unwrap())
    }

    #[test]
    fn fr_s20_a_fresh_server_has_no_owner_name() {
        let s = store();
        assert_eq!(load(&s).unwrap(), OwnerProfile { name: None, source: None });
        // Nothing fills it without a person or the hub: no OS account name is read.
        assert_eq!(clear_set_name(&s).unwrap(), OwnerProfile::default());
        assert_eq!(serde_json::to_value(load(&s).unwrap()).unwrap(), json!({ "name": null, "source": null }));
    }

    #[test]
    fn fr_s20_the_hub_login_names_the_owner_until_a_person_sets_a_name() {
        let s = store();
        note_hub_login(&s, "octocat").unwrap();
        assert_eq!(load(&s).unwrap(), OwnerProfile { name: Some("octocat".into()), source: Some(Source::Hub) });
        // The account was renamed on GitHub: the later login replaces the earlier hub name.
        note_hub_login(&s, "octocat-2").unwrap();
        assert_eq!(load(&s).unwrap().name.as_deref(), Some("octocat-2"));
        assert_eq!(set_name(&s, "  이름  ").unwrap(), Ok(OwnerProfile { name: Some("이름".into()), source: Some(Source::Set) }));
        assert_eq!(serde_json::to_value(load(&s).unwrap()).unwrap(), json!({ "name": "이름", "source": "set" }));
    }

    #[test]
    fn fr_s20_a_set_name_survives_a_hub_check_and_a_removed_one_gives_way() {
        let s = store();
        set_name(&s, "이름").unwrap().unwrap();
        note_hub_login(&s, "octocat").unwrap();
        assert_eq!(load(&s).unwrap().name.as_deref(), Some("이름"), "the hub never replaces a set name");
        assert_eq!(clear_set_name(&s).unwrap(), OwnerProfile::default());
        note_hub_login(&s, "octocat").unwrap();
        assert_eq!(load(&s).unwrap(), OwnerProfile { name: Some("octocat".into()), source: Some(Source::Hub) });
        // Removing a set name leaves a hub name alone.
        assert_eq!(clear_set_name(&s).unwrap().name.as_deref(), Some("octocat"));
        // A login that is not a valid name changes nothing.
        note_hub_login(&s, "  ").unwrap();
        assert_eq!(load(&s).unwrap().name.as_deref(), Some("octocat"));
    }

    #[test]
    fn fr_s20_a_bad_name_is_refused() {
        let s = store();
        assert_eq!(set_name(&s, "   ").unwrap(), Err(NameError::Empty));
        assert_eq!(set_name(&s, "a\nb").unwrap(), Err(NameError::Control));
        assert_eq!(set_name(&s, &"가".repeat(NAME_MAX_CHARS + 1)).unwrap(), Err(NameError::TooLong));
        assert!(set_name(&s, &"가".repeat(NAME_MAX_CHARS)).unwrap().is_ok(), "64 characters, not 64 bytes");
        set_name(&s, "kept").unwrap().unwrap();
        assert_eq!(set_name(&s, "").unwrap(), Err(NameError::Empty));
        assert_eq!(load(&s).unwrap().name.as_deref(), Some("kept"), "a refused name changes nothing");
    }

    async fn call(app: &Router, method: Method, key: Option<&str>, body: Option<serde_json::Value>) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder().method(method).uri("/api/owner/profile");
        if let Some(k) = key {
            req = req.header(OWNER_HEADER, k);
        }
        let req = match body {
            Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())).unwrap(),
            None => req.body(Body::empty()).unwrap(),
        };
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn fr_s20_the_profile_is_read_with_the_token_and_changed_only_by_the_owner() {
        let s = store();
        let owner = Owner::new(Presence::Enforce);
        let app = crate::owner::require(router(s.clone()), owner.clone());
        // Reading needs no owner key (the server token is checked a layer above).
        assert_eq!(call(&app, Method::GET, None, None).await, (StatusCode::OK, json!({ "name": null, "source": null })));
        // Changing it does.
        let (status, body) = call(&app, Method::PUT, None, Some(json!({ "name": "이름" }))).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::FORBIDDEN, Some("owner_required")));
        assert_eq!(call(&app, Method::DELETE, None, None).await.0, StatusCode::FORBIDDEN);
        assert_eq!(load(&s).unwrap(), OwnerProfile::default());
        let claim = owner.next_claim();
        let key = owner.grant(claim, Claimant { pid: 1, exe: "test".into(), name: "test".into() });
        assert_eq!(
            call(&app, Method::PUT, Some(&key), Some(json!({ "name": " 이름 " }))).await,
            (StatusCode::OK, json!({ "name": "이름", "source": "set" }))
        );
        let (status, body) = call(&app, Method::PUT, Some(&key), Some(json!({ "name": " " }))).await;
        assert_eq!((status, body["code"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_name")));
        assert_eq!(call(&app, Method::DELETE, Some(&key), None).await, (StatusCode::OK, json!({ "name": null, "source": null })));
    }
}
