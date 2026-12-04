//! Owner preferences on the server: the time zone, the language and the display name (SPEC `FR-S27`,
//! INTENT D62).
//!
//! | Method | Path | Body | Answer |
//! | ------ | ---- | ---- | ------ |
//! | GET | `/api/owner/preferences` (owner) | none | `{time_zone, language, display_name, effective_time_zone, server_time_zone}` |
//! | PUT | `/api/owner/preferences` (owner) | `{time_zone, language, display_name}` | the GET body; 400 for a bad value |
//!
//! `time_zone` is an IANA name, or `null` for the server's own zone ([`server_time_zone`]), which
//! is resolved on every read so a server moved to another zone follows it. `language` is `ko` or
//! `en`. `display_name` is the name the owner's messages carry on linked channels (the Discord
//! bridge, `FR-L38a`): trimmed, 1 to 100 characters without a control character, `null` for none.
//! A fresh server has `null`, `ko` and `null` ([`OwnerPreferences::default`]).
//!
//! The rest of the server reads the values through [`effective`]: day and week counts (usage,
//! the weekly summary mail) and what the server writes for the owner (mail, notes).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono_tz::Tz;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::Store;

/// Store migration: the one row of owner preferences.
pub const MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS owner_preferences (
    id        INTEGER PRIMARY KEY CHECK (id = 1),
    time_zone    TEXT,
    language     TEXT NOT NULL,
    display_name TEXT
);
";

/// The language of what the server writes for the owner.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Ko,
    En,
}

impl Language {
    /// The wire and store code: `ko` or `en`.
    pub fn code(self) -> &'static str {
        match self {
            Language::Ko => "ko",
            Language::En => "en",
        }
    }

    /// The language of `code`, or `None` for anything but `ko` and `en`.
    pub fn from_code(code: &str) -> Option<Language> {
        match code {
            "ko" => Some(Language::Ko),
            "en" => Some(Language::En),
            _ => None,
        }
    }
}

/// What the owner set: `time_zone` is `None` for the server's own zone, `display_name` `None` for
/// no name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerPreferences {
    pub time_zone: Option<String>,
    pub language: Language,
    pub display_name: Option<String>,
}

/// The values the server uses: the owner's zone, else the server's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preferences {
    pub time_zone: Tz,
    pub language: Language,
    pub display_name: Option<String>,
}

/// The zone named by a detection result; UTC when detection failed or named no IANA zone.
pub fn zone_or_utc<E: std::fmt::Display>(detected: Result<String, E>) -> Tz {
    match detected {
        Ok(name) => name.trim().parse::<Tz>().unwrap_or_else(|_| {
            tracing::debug!("the server's time zone {name:?} is not an IANA zone; using UTC");
            chrono_tz::UTC
        }),
        Err(e) => {
            tracing::debug!("could not detect the server's time zone ({e}); using UTC");
            chrono_tz::UTC
        }
    }
}

/// The IANA zone of the machine the server runs on, UTC when it cannot be detected.
pub fn server_time_zone() -> Tz {
    zone_or_utc(iana_time_zone::get_timezone())
}

/// `stored` resolved against the server's zone `server`.
pub fn resolve(stored: &OwnerPreferences, server: Tz) -> Preferences {
    let time_zone = stored.time_zone.as_deref().and_then(|n| n.parse::<Tz>().ok()).unwrap_or(server);
    Preferences { time_zone, language: stored.language, display_name: stored.display_name.clone() }
}

/// The effective preferences: what the owner set, the server's zone for an unset time zone, and
/// the defaults when the store cannot be read.
pub fn effective(store: &Store) -> Preferences {
    let stored = load(store).unwrap_or_else(|e| {
        tracing::warn!("could not read the owner preferences: {e:#}");
        OwnerPreferences::default()
    });
    resolve(&stored, server_time_zone())
}

/// The longest display name, in characters.
pub const DISPLAY_NAME_MAX: usize = 100;

/// A display name trimmed; `None` for none or a blank name, an error for one too long or with a
/// control character.
pub fn display_name(name: Option<&str>) -> Result<Option<String>, String> {
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        return Ok(None);
    };
    if name.chars().count() > DISPLAY_NAME_MAX {
        return Err(format!("display_name is longer than {DISPLAY_NAME_MAX} characters"));
    }
    if name.chars().any(char::is_control) {
        return Err("display_name has a control character".to_string());
    }
    Ok(Some(name.to_string()))
}

/// Checks a PUT's values: an IANA name or `None`, `ko` or `en`, and a display name or `None`.
pub fn validate(
    time_zone: Option<&str>,
    language: Option<&str>,
    display_name: Option<&str>,
) -> Result<OwnerPreferences, String> {
    let time_zone = match time_zone {
        None => None,
        Some(name) => match name.parse::<Tz>() {
            Ok(tz) => Some(tz.name().to_string()),
            Err(_) => return Err(format!("time_zone {name:?} is not an IANA time zone; use null for the server's zone")),
        },
    };
    let language = match language {
        None => return Err("language is required: \"ko\" or \"en\"".to_string()),
        Some(code) => Language::from_code(code).ok_or_else(|| format!("language {code:?} is not \"ko\" or \"en\""))?,
    };
    let display_name = self::display_name(display_name)?;
    Ok(OwnerPreferences { time_zone, language, display_name })
}

// ---------------------------------------------------------------------------------------------
// Store

/// What the owner set; the defaults when nothing was saved.
pub fn load(store: &Store) -> anyhow::Result<OwnerPreferences> {
    let row: Option<(Option<String>, String, Option<String>)> = store
        .conn()
        .query_row("SELECT time_zone, language, display_name FROM owner_preferences WHERE id = 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    Ok(match row {
        Some((time_zone, language, display_name)) => OwnerPreferences {
            time_zone,
            language: Language::from_code(&language).unwrap_or_default(),
            display_name,
        },
        None => OwnerPreferences::default(),
    })
}

/// Keeps what the owner set.
pub fn save(store: &Store, p: &OwnerPreferences) -> anyhow::Result<()> {
    store.conn().execute(
        "INSERT INTO owner_preferences (id, time_zone, language, display_name) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET time_zone = excluded.time_zone, language = excluded.language,
             display_name = excluded.display_name",
        params![p.time_zone, p.language.code(), p.display_name],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Routes

/// The GET body of `stored` with the server's zone `server`.
pub fn body(stored: &OwnerPreferences, server: Tz) -> Value {
    let e = resolve(stored, server);
    json!({
        "time_zone": stored.time_zone,
        "language": stored.language,
        "display_name": stored.display_name,
        "effective_time_zone": e.time_zone.name(),
        "server_time_zone": server.name(),
    })
}

pub fn router(store: Arc<Store>) -> Router {
    Router::new().route("/api/owner/preferences", get(get_preferences).put(put_preferences)).with_state(store)
}

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

/// The PUT body as sent; [`validate`] checks it.
#[derive(Deserialize)]
struct PutBody {
    #[serde(default)]
    time_zone: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
}

async fn get_preferences(State(store): State<Arc<Store>>) -> Response {
    match load(&store) {
        Ok(p) => Json(body(&p, server_time_zone())).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn put_preferences(State(store): State<Arc<Store>>, raw: Bytes) -> Response {
    let sent: PutBody = match serde_json::from_slice(&raw) {
        Ok(b) => b,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("not a preferences body: {e}")),
    };
    let p = match validate(sent.time_zone.as_deref(), sent.language.as_deref(), sent.display_name.as_deref()) {
        Ok(p) => p,
        Err(msg) => return error(StatusCode::BAD_REQUEST, msg),
    };
    match save(&store, &p) {
        Ok(()) => Json(body(&p, server_time_zone())).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn store() -> Arc<Store> {
        Arc::new(Store::open_in_memory().unwrap())
    }

    async fn call(store: &Arc<Store>, method: &str, body: Option<&str>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri("/api/owner/preferences");
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let req = req.body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
        let resp = router(store.clone()).oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// FR-S27: the table's migration is registered with the store.
    #[test]
    fn fr_s27_the_migration_is_registered() {
        assert!(crate::store::migration_position(MIGRATION).is_some());
    }

    /// FR-S27: a failed detection, or a name that is no IANA zone, is UTC.
    #[test]
    fn fr_s27_the_server_zone_falls_back_to_utc() {
        assert_eq!(zone_or_utc::<String>(Err("no zone".into())), chrono_tz::UTC);
        assert_eq!(zone_or_utc::<String>(Ok("Not/AZone".into())), chrono_tz::UTC);
        assert_eq!(zone_or_utc::<String>(Ok("Asia/Seoul\n".into())), chrono_tz::Asia::Seoul);
    }

    /// FR-S27: a fresh server has no time zone (the server's own) and Korean.
    #[tokio::test]
    async fn fr_s27_a_fresh_server_has_the_defaults() {
        let s = store();
        let (status, v) = call(&s, "GET", None).await;
        assert_eq!(status, StatusCode::OK);
        let server = server_time_zone().name();
        assert_eq!(
            v,
            json!({"time_zone": null, "language": "ko", "display_name": null, "effective_time_zone": server, "server_time_zone": server})
        );
        assert_eq!(effective(&s), Preferences { time_zone: server_time_zone(), language: Language::Ko, display_name: None });
    }

    /// FR-S27: a PUT is kept, answered with the GET body, and read by [`effective`].
    #[tokio::test]
    async fn fr_s27_put_keeps_the_values() {
        let s = store();
        let (status, v) = call(&s, "PUT", Some(r#"{"time_zone":"Asia/Tokyo","language":"en"}"#)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["time_zone"], "Asia/Tokyo");
        assert_eq!(v["language"], "en");
        assert_eq!(v["effective_time_zone"], "Asia/Tokyo");
        assert_eq!(v["server_time_zone"], server_time_zone().name());
        assert_eq!(call(&s, "GET", None).await.1, v);
        assert_eq!(v["display_name"], Value::Null);
        assert_eq!(
            effective(&s),
            Preferences { time_zone: chrono_tz::Asia::Tokyo, language: Language::En, display_name: None }
        );

        let (status, v) = call(&s, "PUT", Some(r#"{"time_zone":null,"language":"ko"}"#)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["time_zone"], Value::Null);
        assert_eq!(v["effective_time_zone"], server_time_zone().name());
        assert_eq!(effective(&s).time_zone, server_time_zone());
    }

    /// FR-S27: a bad zone or language is 400 and keeps the stored values.
    #[tokio::test]
    async fn fr_s27_put_refuses_bad_values() {
        let s = store();
        assert_eq!(call(&s, "PUT", Some(r#"{"time_zone":"UTC","language":"en"}"#)).await.0, StatusCode::OK);
        for bad in [
            r#"{"time_zone":"Mars/Olympus","language":"ko"}"#,
            r#"{"time_zone":"","language":"ko"}"#,
            r#"{"time_zone":"Asia/Seoul","language":"ja"}"#,
            r#"{"time_zone":"Asia/Seoul"}"#,
            r#"{"time_zone":9,"language":"ko"}"#,
            "not json",
        ] {
            let (status, v) = call(&s, "PUT", Some(bad)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
            assert!(v["error"].is_string(), "{bad}");
        }
        assert_eq!(
            load(&s).unwrap(),
            OwnerPreferences { time_zone: Some("UTC".into()), language: Language::En, display_name: None }
        );
    }

    /// FR-S27: the display name is trimmed, kept, read by [`effective`], and cleared by null, an
    /// unset field or a blank name.
    #[tokio::test]
    async fn fr_s27_put_keeps_the_display_name() {
        let s = store();
        let (status, v) = call(&s, "PUT", Some(r#"{"time_zone":null,"language":"ko","display_name":"  Brew  "}"#)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["display_name"], "Brew");
        assert_eq!(call(&s, "GET", None).await.1["display_name"], "Brew");
        assert_eq!(effective(&s).display_name.as_deref(), Some("Brew"));

        for clear in [
            r#"{"language":"ko","display_name":null}"#,
            r#"{"language":"ko"}"#,
            r#"{"language":"ko","display_name":"   "}"#,
        ] {
            assert_eq!(call(&s, "PUT", Some(r#"{"language":"ko","display_name":"Brew"}"#)).await.0, StatusCode::OK);
            let (status, v) = call(&s, "PUT", Some(clear)).await;
            assert_eq!(status, StatusCode::OK, "{clear}");
            assert_eq!(v["display_name"], Value::Null, "{clear}");
            assert_eq!(effective(&s).display_name, None, "{clear}");
        }

        let hundred = "가".repeat(DISPLAY_NAME_MAX);
        let (status, v) = call(&s, "PUT", Some(json!({"language": "ko", "display_name": hundred}).to_string().as_str())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["display_name"], hundred.as_str());
    }

    /// FR-S27: a display name too long or with a control character is 400 and keeps the stored one.
    #[tokio::test]
    async fn fr_s27_put_refuses_a_bad_display_name() {
        let s = store();
        assert_eq!(call(&s, "PUT", Some(r#"{"language":"ko","display_name":"Brew"}"#)).await.0, StatusCode::OK);
        for bad in [
            json!({"language": "ko", "display_name": "a".repeat(DISPLAY_NAME_MAX + 1)}),
            json!({"language": "ko", "display_name": "Br\new"}),
            json!({"language": "ko", "display_name": "Br\u{7}ew"}),
            json!({"language": "ko", "display_name": 7}),
        ] {
            let (status, v) = call(&s, "PUT", Some(bad.to_string().as_str())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
            assert!(v["error"].is_string(), "{bad}");
        }
        assert_eq!(load(&s).unwrap().display_name.as_deref(), Some("Brew"));
    }
}
