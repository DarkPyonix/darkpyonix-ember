//! An extension's `.vsix` from a user market, for a node (SPEC FR-L31.14a (4), #1483, the
//! owner's choice B of 2026-12-23).
//!
//! The server reads the extension's record from the market (`{base}/api/{namespace}/{name}`),
//! picks a version the node's OSE can run (`choose`) and the file for the node's platform, downloads it and checks that it is the extension that
//! was asked for; the node stores it in its manager and installs it by its SHA-256. The node and
//! the OSE never contact the market. A download carries no Ember credential, stays on `https`
//! off the Microsoft Marketplace's hosts at every hop, follows at most [`REDIRECTS_MAX`]
//! redirects (Open VSX itself answers a download with one) and is at most [`VSIX_MAX`] bytes.

use std::io::Read;
use std::time::Duration;

use ember_network::editor_config::{extension_spec, BundledVsix};
use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::{RefusalCode, MAX_WRITE};
use serde_json::Value;

use super::ide_markets::{marketplace_host, Probe};

/// The largest VSIX taken: what the manager stores (core FR-M10) and one work item carries.
pub const VSIX_MAX: usize = MAX_WRITE as usize;
/// The most redirects one download follows.
pub const REDIRECTS_MAX: usize = 3;
/// Longest wait for one file to reach the node's manager.
pub const PUT_TIMEOUT: Duration = Duration::from_secs(300);
/// The most bytes read of a VSIX's `package.json`.
const MANIFEST_MAX: u64 = 1024 * 1024;

/// Why a market's extension did not reach the node.
#[derive(Debug, thiserror::Error)]
pub enum MarketError {
    #[error("이 마켓에는 이 컴퓨터({0})용 파일이 없습니다.")]
    NoFile(String),
    #[error("이 마켓에는 이 컴퓨터의 에디터({0})에서 쓸 수 있는 버전이 없습니다.")]
    NoVersion(String),
    #[error("마켓에서 확장을 받지 못했습니다: {0}")]
    Market(String),
    #[error("마켓이 다른 확장을 보냈습니다: {0}")]
    Mismatch(String),
    #[error("파일이 Microsoft Marketplace에 있어 받을 수 없습니다. 약관상 Microsoft 제품에서만 쓸 수 있습니다.")]
    Marketplace,
    #[error("이 컴퓨터의 ember-node가 오래되어 이 마켓의 확장을 설치할 수 없습니다. ember-node를 업데이트하세요.")]
    OldNode,
    #[error(transparent)]
    Node(#[from] WorkError),
}

/// VS Code's name for a node's platform (`std::env::consts::OS` and `ARCH`), as a gallery's
/// `downloads` lists them.
pub fn target_platform(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-x64",
        ("linux", "x86_64") => "linux-x64",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", "arm") => "linux-armhf",
        ("windows", "x86_64") => "win32-x64",
        ("windows", "aarch64") => "win32-arm64",
        _ => return None,
    })
}

/// The file of `record` for `target`: its own, else the universal one.
fn file_url(record: &Value, target: Option<&str>) -> Option<String> {
    let url = if let Some(downloads) = record["downloads"].as_object() {
        target.and_then(|t| downloads.get(t)).or_else(|| downloads.get("universal"))
    } else {
        // A gallery without `downloads` names one file and its platform.
        let platform = record["targetPlatform"].as_str().unwrap_or("universal");
        (platform == "universal" || Some(platform) == target).then(|| &record["files"]["download"])
    };
    url?.as_str().map(String::from)
}

/// `url` when a download may go there.
fn allowed(url: url::Url) -> Result<url::Url, MarketError> {
    if url.scheme() != "https" {
        return Err(MarketError::Market("https가 아닌 주소입니다".into()));
    }
    if marketplace_host(url.host_str().unwrap_or_default()) {
        return Err(MarketError::Marketplace);
    }
    Ok(url)
}

async fn download(probe: &dyn Probe, url: &str) -> Result<Vec<u8>, MarketError> {
    let bad = |e: url::ParseError| MarketError::Market(format!("주소가 올바르지 않습니다: {e}"));
    let mut at = allowed(url::Url::parse(url).map_err(bad)?)?;
    for _ in 0..=REDIRECTS_MAX {
        let (status, location, body) = probe.download(at.as_str()).await.map_err(|e| MarketError::Market(e.to_string()))?;
        match (status, location) {
            (200, _) if body.len() > VSIX_MAX => {
                return Err(MarketError::Market(format!("파일이 {} MiB보다 큽니다", VSIX_MAX >> 20)));
            }
            (200, _) => return Ok(body),
            (300..=399, Some(to)) => at = allowed(at.join(&to).map_err(bad)?)?,
            (status, _) => return Err(MarketError::Market(format!("파일 요청에 {status}로 답했습니다"))),
        }
    }
    Err(MarketError::Market("리디렉션이 너무 많습니다".into()))
}

/// Checks that `data` is a VSIX of `id` at `version`, by its `extension/package.json`.
fn check(data: &[u8], id: &str, version: &str) -> Result<(), MarketError> {
    let no_vsix = |e: String| MarketError::Market(format!("VSIX 파일이 아닙니다: {e}"));
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data)).map_err(|e| no_vsix(e.to_string()))?;
    let entry = zip.by_name("extension/package.json").map_err(|e| no_vsix(e.to_string()))?;
    let mut text = Vec::new();
    entry.take(MANIFEST_MAX).read_to_end(&mut text).map_err(|e| no_vsix(e.to_string()))?;
    let manifest: Value = serde_json::from_slice(&text).map_err(|e| no_vsix(e.to_string()))?;
    let field = |name: &str| manifest[name].as_str().unwrap_or_default();
    let found = format!("{}.{}", field("publisher"), field("name"));
    if !found.eq_ignore_ascii_case(id) || field("version") != version {
        return Err(MarketError::Mismatch(format!("{id} {version} 대신 {found} {}", field("version"))));
    }
    Ok(())
}

/// Whether an extension's `engines.vscode` range takes the editor's version, read as VS Code
/// reads it: a bare version means that version alone, and a `-date` suffix is left out. A range
/// that cannot be read fits nothing.
pub fn engine_fits(range: &str, editor: &str) -> bool {
    let range = range.trim().split('-').next().unwrap_or_default();
    let bare = range.split('.').count() == 3 && range.split('.').all(|part| part.parse::<u64>().is_ok());
    let range = if bare { format!("={range}") } else { range.to_string() };
    if range.is_empty() {
        return false;
    }
    match (semver::VersionReq::parse(&range), semver::Version::parse(editor)) {
        (Ok(range), Ok(editor)) => range.matches(&editor),
        _ => false,
    }
}

/// Whether the market's newest `record` can be installed as it is: no pre-release, and an engine
/// range that takes the editor. An editor whose version is unknown is no reason against it.
fn fits(record: &Value, editor: Option<&str>) -> bool {
    let engine = record["engines"]["vscode"].as_str();
    let runs = match (engine, editor) {
        (Some(range), Some(editor)) => engine_fits(range, editor),
        _ => true,
    };
    runs && record["preRelease"].as_bool() != Some(true)
}

/// The version of `id` the OSE would install from this market: the newest stable one for `target`
/// that `editor` can run, else the newest such pre-release. The market lists newest first.
async fn choose(
    probe: &dyn Probe,
    base: &str,
    id: &str,
    target: Option<&str>,
    editor: Option<&str>,
) -> Result<String, MarketError> {
    let market = |m: String| MarketError::Market(m);
    // Filter 7 is the extension's name; flags 0x1 and 0x10 ask for the versions and their
    // properties (VS Code's extensionGalleryService).
    let body = serde_json::json!({
        "filters": [{ "criteria": [
            { "filterType": 8, "value": "Microsoft.VisualStudio.Code" },
            { "filterType": 7, "value": id },
        ], "pageNumber": 1, "pageSize": 1 }],
        "flags": 0x11,
    });
    let (status, _, body) =
        probe.query(&format!("{base}/vscode/gallery/extensionquery"), body).await.map_err(|e| market(e.to_string()))?;
    if status != 200 {
        return Err(market(format!("버전 목록 요청에 {status}로 답했습니다")));
    }
    let answer: Value = serde_json::from_slice(&body).map_err(|e| market(e.to_string()))?;
    let versions = answer["results"][0]["extensions"][0]["versions"].as_array().cloned().unwrap_or_default();
    let property = |version: &Value, name: &str| {
        let key = format!("Microsoft.VisualStudio.Code.{name}");
        let found = version["properties"].as_array()?.iter().find(|p| p["key"] == key.as_str())?;
        found["value"].as_str().map(String::from)
    };
    let mut pre_release = None;
    for version in &versions {
        let platform = version["targetPlatform"].as_str().unwrap_or("universal");
        let runs = match (property(version, "Engine"), editor) {
            (Some(range), Some(editor)) => engine_fits(&range, editor),
            _ => true,
        };
        if !runs || (platform != "universal" && Some(platform) != target) {
            continue;
        }
        let Some(number) = version["version"].as_str() else { continue };
        if property(version, "PreRelease").as_deref() != Some("true") {
            return Ok(number.to_string());
        }
        pre_release.get_or_insert_with(|| number.to_string());
    }
    pre_release.ok_or_else(|| MarketError::NoVersion(editor.unwrap_or("버전을 알 수 없음").into()))
}

/// The market's record of extension `id`, at `version` or its newest.
async fn record(probe: &dyn Probe, base: &str, id: &str, version: Option<&str>) -> Result<Value, MarketError> {
    let market = |m: String| MarketError::Market(m);
    let mut url = format!("{base}/api/{}", id.replacen('.', "/", 1));
    if let Some(v) = version {
        url = format!("{url}/{v}");
    }
    let (status, _, body) = probe.probe(&url).await.map_err(|e| market(e.to_string()))?;
    match status {
        200 => {}
        404 => return Err(market(format!("{id} 확장이 없습니다"))),
        other => return Err(market(format!("확장 정보 요청에 {other}로 답했습니다"))),
    }
    let record: Value = serde_json::from_slice(&body).map_err(|e| market(e.to_string()))?;
    let found = record["version"].as_str().unwrap_or_default();
    if found.is_empty() || version.is_some_and(|v| v != found) {
        return Err(MarketError::Mismatch(format!("{id} 버전 {found:?}")));
    }
    extension_spec(id, Some(found)).map_err(market)?;
    Ok(record)
}

/// The file of extension `id` for `target`, with the version it has: `version`, else the one
/// `editor` can run ([`choose`]). `base` is a market's checked address.
async fn fetch(
    probe: &dyn Probe,
    base: &str,
    id: &str,
    version: Option<&str>,
    target: Option<&str>,
    editor: Option<&str>,
) -> Result<(BundledVsix, String), MarketError> {
    let mut record = self::record(probe, base, id, version).await?;
    if version.is_none() && !fits(&record, editor) {
        let chosen = choose(probe, base, id, target, editor).await?;
        record = self::record(probe, base, id, Some(&chosen)).await?;
    }
    let found = record["version"].as_str().unwrap_or_default().to_string();
    let file = file_url(&record, target).ok_or_else(|| MarketError::NoFile(target.unwrap_or("알 수 없는 플랫폼").into()))?;
    let data = download(probe, &file).await?;
    let (id, wanted) = (id.to_string(), found.clone());
    // Hashing and unpacking up to 64 MiB stays off the async workers.
    let vsix = tokio::task::spawn_blocking(move || {
        check(&data, &id, &wanted)?;
        Ok::<_, MarketError>(BundledVsix::from_bytes(id, data))
    })
    .await
    .map_err(|e| MarketError::Market(e.to_string()))??;
    Ok((vsix, found))
}

/// Installs `id` from the market at `base` on `node`: the manager's status and body. The install
/// is asked for only after the node stored the file, so a node that cannot take it never installs
/// the same id from Open VSX.
pub async fn install(
    probe: &dyn Probe,
    base: &str,
    node: &WorkClient,
    id: &str,
    version: Option<&str>,
    install_timeout: Duration,
) -> Result<(u16, Vec<u8>), MarketError> {
    let about = node.with_editor().await?;
    let target = target_platform(&about.os, &about.arch);
    let (vsix, version) = fetch(probe, base, id, version, target, about.ose_version.as_deref()).await?;
    match timed(PUT_TIMEOUT, node.put_ose_vsix(&vsix.sha256, &vsix.data)).await {
        Err(MarketError::Node(e)) if e.code() == Some(RefusalCode::UnknownKind) => return Err(MarketError::OldNode),
        put => put?,
    }
    timed(install_timeout, node.install_ose_vsix(id, &version, &vsix.sha256)).await
}

async fn timed<T>(limit: Duration, work: impl std::future::Future<Output = Result<T, WorkError>>) -> Result<T, MarketError> {
    match tokio::time::timeout(limit, work).await {
        Ok(answer) => Ok(answer?),
        Err(_) => Err(MarketError::Node(WorkError::Transport("the extension request timed out".into()))),
    }
}
