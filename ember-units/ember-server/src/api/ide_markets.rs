//! The market list of the Ember 에디터 extensions panel (SPEC FR-L31.14a, #1483).
//!
//! | Method | Path | Body | Answer |
//! | ------ | ---- | ---- | ------ |
//! | GET | `/api/ide/markets` | none | 200 `{markets:[{id,name,url,removable}]}`, Open VSX first |
//! | POST | `/api/ide/markets` (owner) | `{"name","url"}` | 200 the market; 400 `{error,reason}` |
//! | DELETE | `/api/ide/markets/{id}` (owner) | none | 200 `{removed}`; 400 for Open VSX |
//!
//! Open VSX is built in and never stored. A market's address is an `https://` base with no user
//! info, query or fragment; the Microsoft Marketplace is refused by host (case, a trailing dot
//! and IDN normalised) when it is added and again whenever it is used, so an entry written into
//! the store by other means is refused too (its terms allow only Microsoft products, INTENT D10).
//! Adding asks `{url}/api/-/search?size=1` once with no redirect followed: a redirect to the
//! Marketplace, any other redirect, or an answer that is not an Open VSX search object is refused.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::Store;

/// The built-in market's id.
pub const OPEN_VSX_ID: &str = "openvsx";
/// The built-in market's base address (the OSE's product gallery, `.github/scripts/ose`).
pub const OPEN_VSX_URL: &str = super::ide_extensions::OPEN_VSX;
const NAME_MAX: usize = 60;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_BODY_CAP: usize = 1024 * 1024;
const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
/// rust-analyzer's answer, with some 2,000 version and platform entries, was 4.1 MB (2026-12-23).
const QUERY_BODY_CAP: usize = 16 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

pub const MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS ide_markets (
    id       TEXT PRIMARY KEY,
    name     TEXT NOT NULL,
    url      TEXT NOT NULL,
    added_by TEXT NOT NULL,
    added_at INTEGER NOT NULL
);
";

/// Why a market is refused. The text is shown under the address field.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("Microsoft Marketplace는 추가할 수 없습니다. 약관상 Microsoft 제품에서만 쓸 수 있습니다.")]
    Marketplace,
    #[error("Open VSX 호환 갤러리가 아닙니다.")]
    NotGallery,
    #[error("주소가 올바르지 않습니다: {0}")]
    BadAddress(String),
    #[error("이름은 1자에서 60자까지입니다.")]
    BadName,
}

impl Refusal {
    fn code(&self) -> &'static str {
        match self {
            Refusal::Marketplace => "marketplace",
            Refusal::NotGallery => "not_gallery",
            Refusal::BadAddress(_) => "bad_address",
            Refusal::BadName => "bad_name",
        }
    }
}

/// Whether `host` is one of the Microsoft Marketplace's hosts, after IDNA mapping, lower case
/// and dropping a trailing dot.
pub fn marketplace_host(host: &str) -> bool {
    let ascii = match url::Url::parse(&format!("https://{host}/")) {
        Ok(u) => u.host_str().unwrap_or_default().to_string(),
        Err(_) => host.to_ascii_lowercase(),
    };
    let h = ascii.trim_end_matches('.');
    h == "marketplace.visualstudio.com" || h == "vsassets.io" || h.ends_with(".vsassets.io")
}

/// The normalised base address of a market, or why it is refused.
pub fn market_url(raw: &str) -> Result<String, Refusal> {
    let u = url::Url::parse(raw.trim()).map_err(|e| Refusal::BadAddress(e.to_string()))?;
    if u.scheme() != "https" {
        return Err(Refusal::BadAddress("https:// 주소만 쓸 수 있습니다".into()));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(Refusal::BadAddress("사용자 정보를 넣을 수 없습니다".into()));
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err(Refusal::BadAddress("쿼리나 조각을 넣을 수 없습니다".into()));
    }
    let host = u.host_str().ok_or_else(|| Refusal::BadAddress("호스트가 없습니다".into()))?;
    if marketplace_host(host) {
        return Err(Refusal::Marketplace);
    }
    let host = host.trim_end_matches('.');
    let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = u.path().trim_end_matches('/');
    Ok(format!("https://{host}{port}{path}"))
}

/// The verdict on the add-time test request: its status, its `Location` and its body.
pub fn probe_verdict(status: u16, location: Option<&str>, body: &[u8]) -> Result<(), Refusal> {
    if (300..400).contains(&status) {
        let to_marketplace = location
            .and_then(|l| url::Url::parse(l).ok())
            .and_then(|u| u.host_str().map(marketplace_host))
            .unwrap_or(false);
        return Err(if to_marketplace { Refusal::Marketplace } else { Refusal::NotGallery });
    }
    if status != 200 {
        return Err(Refusal::NotGallery);
    }
    let v: Value = serde_json::from_slice(body).map_err(|_| Refusal::NotGallery)?;
    if v.get("extensions").is_some_and(Value::is_array) {
        Ok(())
    } else {
        Err(Refusal::NotGallery)
    }
}

/// One market as the client sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Market {
    pub id: String,
    pub name: String,
    pub url: String,
    pub removable: bool,
}

/// What a market id stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolve {
    Url(String),
    Unknown,
    Refused(Refusal),
}

/// The requests to a market: status, `Location` and body, with no redirect followed.
#[async_trait::async_trait]
pub trait Probe: Send + Sync {
    /// A small answer: the add-time test request, or an extension's record.
    async fn probe(&self, url: &str) -> anyhow::Result<(u16, Option<String>, Vec<u8>)>;

    /// A `POST` to the market's VS Code gallery: every version of an extension (`market_vsix`).
    async fn query(&self, url: &str, body: Value) -> anyhow::Result<(u16, Option<String>, Vec<u8>)>;

    /// An extension's file (`market_vsix`).
    async fn download(&self, url: &str) -> anyhow::Result<(u16, Option<String>, Vec<u8>)>;
}

/// The real requests: no Ember credential, no redirect; an answer within [`PROBE_TIMEOUT`] and
/// [`PROBE_BODY_CAP`] bytes, a version list within [`QUERY_TIMEOUT`] and [`QUERY_BODY_CAP`], a file within [`DOWNLOAD_TIMEOUT`] and the manager's limit.
pub struct HttpProbe {
    http: reqwest::Client,
}

impl HttpProbe {
    pub fn new() -> HttpProbe {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("an HTTP client");
        HttpProbe { http }
    }

    async fn send(request: reqwest::RequestBuilder, timeout: Duration, cap: usize) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
        let mut res = request.timeout(timeout).send().await?;
        let status = res.status().as_u16();
        let location = res.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()).map(str::to_string);
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await? {
            body.extend_from_slice(&chunk);
            if body.len() > cap {
                anyhow::bail!("the answer is over {cap} bytes");
            }
        }
        Ok((status, location, body))
    }
}

impl Default for HttpProbe {
    fn default() -> Self {
        HttpProbe::new()
    }
}

#[async_trait::async_trait]
impl Probe for HttpProbe {
    async fn probe(&self, url: &str) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
        Self::send(self.http.get(url), PROBE_TIMEOUT, PROBE_BODY_CAP).await
    }

    async fn query(&self, url: &str, body: Value) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
        let request = self.http.post(url).header("Accept", "application/json;api-version=3.0-preview.1").json(&body);
        Self::send(request, QUERY_TIMEOUT, QUERY_BODY_CAP).await
    }

    async fn download(&self, url: &str) -> anyhow::Result<(u16, Option<String>, Vec<u8>)> {
        Self::send(self.http.get(url), DOWNLOAD_TIMEOUT, super::market_vsix::VSIX_MAX).await
    }
}

/// The stored market list.
pub struct Markets {
    store: Arc<Store>,
    probe: Arc<dyn Probe>,
}

impl Markets {
    pub fn new(store: Arc<Store>, probe: Arc<dyn Probe>) -> Markets {
        Markets { store, probe }
    }

    /// How the server asks a market.
    pub fn probe(&self) -> &dyn Probe {
        self.probe.as_ref()
    }

    fn open_vsx() -> Market {
        Market { id: OPEN_VSX_ID.into(), name: "Open VSX".into(), url: OPEN_VSX_URL.into(), removable: false }
    }

    /// Open VSX, then the user's markets in the order they were added.
    pub fn list(&self) -> anyhow::Result<Vec<Market>> {
        let conn = self.store.conn();
        let mut stmt = conn.prepare("SELECT id, name, url FROM ide_markets ORDER BY added_at, id")?;
        let rows = stmt.query_map([], |r| {
            Ok(Market { id: r.get(0)?, name: r.get(1)?, url: r.get(2)?, removable: true })
        })?;
        let mut out = vec![Markets::open_vsx()];
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Checks and stores a market.
    pub async fn add(&self, name: &str, url: &str, by: &str) -> Result<Market, Refusal> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > NAME_MAX {
            return Err(Refusal::BadName);
        }
        let base = market_url(url)?;
        let (status, location, body) = self
            .probe
            .probe(&format!("{base}/api/-/search?size=1"))
            .await
            .map_err(|_| Refusal::NotGallery)?;
        probe_verdict(status, location.as_deref(), &body)?;
        let market = Market { id: format!("m{}", uuid::Uuid::new_v4().simple()), name: name.to_string(), url: base, removable: true };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        self.store
            .conn()
            .execute(
                "INSERT INTO ide_markets (id, name, url, added_by, added_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![market.id, market.name, market.url, by, now],
            )
            .map_err(|e| Refusal::BadAddress(e.to_string()))?;
        Ok(market)
    }

    /// Removes a user market: true when one was removed. Open VSX is an error.
    pub fn remove(&self, id: &str) -> anyhow::Result<bool> {
        if id == OPEN_VSX_ID {
            anyhow::bail!("Open VSX는 지울 수 없습니다");
        }
        Ok(self.store.conn().execute("DELETE FROM ide_markets WHERE id = ?1", [id])? > 0)
    }

    /// The base address of market `id`, checked again against the Marketplace.
    pub fn resolve(&self, id: &str) -> anyhow::Result<Resolve> {
        if id == OPEN_VSX_ID {
            return Ok(Resolve::Url(OPEN_VSX_URL.into()));
        }
        let url: Option<String> = {
            let conn = self.store.conn();
            let mut stmt = conn.prepare("SELECT url FROM ide_markets WHERE id = ?1")?;
            let mut rows = stmt.query([id])?;
            match rows.next()? {
                Some(r) => Some(r.get(0)?),
                None => None,
            }
        };
        Ok(match url {
            None => Resolve::Unknown,
            Some(u) => {
                let host = url::Url::parse(&u).ok().and_then(|p| p.host_str().map(str::to_string)).unwrap_or_default();
                if marketplace_host(&host) {
                    Resolve::Refused(Refusal::Marketplace)
                } else {
                    Resolve::Url(u)
                }
            }
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddRequest {
    name: String,
    url: String,
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

pub fn router(markets: Arc<Markets>) -> Router {
    Router::new()
        .route("/api/ide/markets", get(list).post(add))
        .route("/api/ide/markets/{id}", delete(remove))
        .with_state(markets)
}

async fn list(State(m): State<Arc<Markets>>) -> Response {
    match m.list() {
        Ok(markets) => Json(json!({ "markets": markets })).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn add(State(m): State<Arc<Markets>>, req: axum::extract::Request) -> Response {
    let by = crate::editor_settings::caller_name(req.extensions());
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let r: AddRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("invalid body: {e}")),
    };
    match m.add(&r.name, &r.url, &by).await {
        Ok(market) => Json(market).into_response(),
        Err(refusal) => (StatusCode::BAD_REQUEST, Json(json!({ "error": refusal.to_string(), "reason": refusal.code() }))).into_response(),
    }
}

async fn remove(State(m): State<Arc<Markets>>, Path(id): Path<String>) -> Response {
    match m.remove(&id) {
        Ok(removed) => Json(json!({ "removed": removed })).into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, e.to_string()),
    }
}
