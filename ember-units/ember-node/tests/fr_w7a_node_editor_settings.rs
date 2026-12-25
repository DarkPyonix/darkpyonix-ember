//! SPEC FR-W7a (`INTENT.md` D56, #1121): a node applies the editor settings the server sends
//! through its DarkPyonix manager, reports per field, keeps them, and applies them again at start.
//!
//! SPEC FR-W6 (#1235, #1489, core FR-M10 and #173): the node keeps each VSIX the server sends
//! before the settings in its state folder as `editor/vsix/<sha256>.vsix` (0600), tells the server
//! which ones it lacks, stores them in the manager from there at every apply (a restart and
//! `vsix_missing` included), names them in every runtime's presets, and keeps `vsc` settings
//! pending until VS Code runs. An extension with a corrupt or missing file is left out and
//! reported, and files no setting names are removed.
//!
//! The manager is a fake: an axum server with `GET /api/editor` (the installed runtimes the test
//! sets), `POST /api/editor/{runtime}/launch` (records the runtime; launching `vsc` makes its
//! editor server present), `PUT /api/editor/vsix/{sha256}` (stores the body after checking its
//! hash, 400 `vsix_hash_mismatch` otherwise; 404 on a manager from before #173) and
//! `PUT /api/editor/{runtime}/presets` (which records the body and answers, in this order: 409
//! `editor_server_missing` for `vsc` while VS Code was never started, 422 `vsix_missing` for an
//! extension whose `vsix` is not stored, 409 `conflict` for extensions sent to `vsc` on a manager
//! from before #173, and 422 `extension_failed` for the extension `fail.ext`). The DarkPyonix CLI
//! is a fake too: a shell
//! script given with `Node::with_darkpyonix_bin` (the same thing `DARKPYONIX_BIN` names) that
//! appends its arguments to a log and fails when an argument is `--fail-me` or the runtime is
//! `script` with a script containing `FAIL`. Not covered: a real manager and CLI, and an install
//! that downloads anything.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path as AxPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use ember_node::api::Node;
use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerGate, Transport};
use ember_network::work::{client::WorkClient, OseTarget, RefusalCode};
use ember_node::config::NodeConfig;
use ember_node::editor_manager::{EditorRelays, ManagerSource, OSE_RELEASE};
use ember_node::editor_settings::{
    self, OseInstall, NOT_READY, NO_MANAGER, SCRIPT_FILE, SETTINGS_FILE, VSC_LICENCE, VSC_PENDING,
};
use ember_network::editor_config::{
    ApplyReport, BundledVsix, EditorServer, EditorSettingsState, NodeEditorSettings, THEME_EXTENSION,
};
use serde_json::{json, Value};

const TOKEN: &str = "node-token";
const MANAGER_TOKEN: &str = "manager-master-token";
const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone)]
struct FakeManager {
    /// The runtimes `GET /api/editor` lists as installed.
    installed: Arc<Mutex<Vec<String>>>,
    default_runtime: Arc<Mutex<String>>,
    /// `(runtime, body)` of every presets request.
    presets: Arc<Mutex<Vec<(String, Value)>>>,
    status_calls: Arc<Mutex<usize>>,
    /// The runtime of every launch, in order.
    launches: Arc<Mutex<Vec<String>>>,
    /// The VSIX files stored, by SHA-256.
    vsix: Arc<Mutex<std::collections::HashMap<String, Vec<u8>>>>,
    /// The SHA-256 of every VSIX upload, in order.
    uploads: Arc<Mutex<Vec<String>>>,
    /// `code serve-web` was never started: `vsc` presets answer 409 `editor_server_missing`
    /// until `vsc` is launched.
    serve_web_missing: Arc<Mutex<bool>>,
    /// A manager from before core #173: no VSIX route, and 409 for extensions sent to `vsc`.
    before_173: Arc<Mutex<bool>>,
    /// Forget the stored VSIX files before the next presets request (a manager that lost them).
    forget_once: Arc<Mutex<bool>>,
}

impl FakeManager {
    fn new(installed: &[&str], default_runtime: &str) -> Self {
        FakeManager {
            installed: Arc::new(Mutex::new(installed.iter().map(|s| s.to_string()).collect())),
            default_runtime: Arc::new(Mutex::new(default_runtime.to_string())),
            presets: Arc::new(Mutex::new(Vec::new())),
            status_calls: Arc::new(Mutex::new(0)),
            launches: Arc::new(Mutex::new(Vec::new())),
            vsix: Arc::new(Mutex::new(std::collections::HashMap::new())),
            uploads: Arc::new(Mutex::new(Vec::new())),
            serve_web_missing: Arc::new(Mutex::new(false)),
            before_173: Arc::new(Mutex::new(false)),
            forget_once: Arc::new(Mutex::new(false)),
        }
    }

    fn router(&self) -> Router {
        Router::new()
            .route("/api/editor", get(fake_status))
            .route("/api/editor/{runtime}/presets", put(fake_presets))
            .route("/api/editor/{runtime}/launch", post(fake_launch))
            .route("/api/editor/vsix/{sha256}", put(fake_vsix).layer(axum::extract::DefaultBodyLimit::disable()))
            .with_state(self.clone())
    }
}

fn manager_error(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
}

async fn fake_launch(State(m): State<FakeManager>, AxPath(runtime): AxPath<String>, h: HeaderMap) -> Response {
    if !bearer_ok(&h) {
        return manager_error(StatusCode::UNAUTHORIZED, "unauthorized", "bad token");
    }
    m.launches.lock().unwrap().push(runtime.clone());
    if runtime != "vsc" && !m.installed.lock().unwrap().contains(&runtime) {
        return manager_error(StatusCode::CONFLICT, "conflict", &format!("the {runtime} editor server is not installed"));
    }
    if runtime == "vsc" {
        // code serve-web runs now and has fetched its server.
        *m.serve_web_missing.lock().unwrap() = false;
    }
    Json(json!({ "ticket": "ticket", "path": format!("/ide/{runtime}/"), "commit": "abc", "version": "1.0.0" })).into_response()
}

async fn fake_vsix(State(m): State<FakeManager>, AxPath(sha): AxPath<String>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    use sha2::{Digest, Sha256};
    if !bearer_ok(&h) {
        return manager_error(StatusCode::UNAUTHORIZED, "unauthorized", "bad token");
    }
    if *m.before_173.lock().unwrap() {
        return StatusCode::NOT_FOUND.into_response();
    }
    m.uploads.lock().unwrap().push(sha.clone());
    if hex::encode(Sha256::digest(&body)) != sha {
        return manager_error(StatusCode::BAD_REQUEST, "vsix_hash_mismatch", "hash mismatch");
    }
    let new = m.vsix.lock().unwrap().insert(sha, body.to_vec()).is_none();
    (if new { StatusCode::CREATED } else { StatusCode::NO_CONTENT }).into_response()
}

fn bearer_ok(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {MANAGER_TOKEN}"))
}

async fn fake_status(State(m): State<FakeManager>, h: HeaderMap) -> Response {
    if !bearer_ok(&h) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": { "code": "unauthorized", "message": "bad token" } }))).into_response();
    }
    *m.status_calls.lock().unwrap() += 1;
    let runtimes: Vec<Value> = m
        .installed
        .lock()
        .unwrap()
        .iter()
        .map(|r| json!({ "runtime": r, "version": "1.139.1", "commit": "abc", "state": "stopped", "path": format!("/ide/{r}/") }))
        .collect();
    Json(json!({ "runtimes": runtimes, "default_runtime": *m.default_runtime.lock().unwrap(), "autostart": true })).into_response()
}

async fn fake_presets(State(m): State<FakeManager>, AxPath(runtime): AxPath<String>, h: HeaderMap, Json(body): Json<Value>) -> Response {
    if !bearer_ok(&h) {
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": { "code": "unauthorized", "message": "bad token" } }))).into_response();
    }
    m.presets.lock().unwrap().push((runtime.clone(), body.clone()));
    let exts = body.get("extensions").and_then(Value::as_array).cloned().unwrap_or_default();
    let before_173 = *m.before_173.lock().unwrap();
    if runtime == "vsc" && !before_173 && *m.serve_web_missing.lock().unwrap() {
        return manager_error(StatusCode::CONFLICT, "editor_server_missing", "launch vsc, then send again");
    }
    if std::mem::take(&mut *m.forget_once.lock().unwrap()) {
        m.vsix.lock().unwrap().clear();
    }
    for e in &exts {
        if let Some(sha) = e.get("vsix").and_then(Value::as_str) {
            if !m.vsix.lock().unwrap().contains_key(sha) {
                return manager_error(StatusCode::UNPROCESSABLE_ENTITY, "vsix_missing", &format!("no VSIX {sha}"));
            }
        }
    }
    if runtime == "vsc" && before_173 && !exts.is_empty() {
        return manager_error(StatusCode::CONFLICT, "conflict", "vsc takes no extensions");
    }
    if exts.iter().any(|e| e["id"] == "fail.ext") {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": { "code": "extension_failed", "message": "fail.ext was not installed",
                "data": { "id": "fail.ext", "output": "Extension 'fail.ext' not found." } } })),
        )
            .into_response();
    }
    Json(body).into_response()
}

async fn start_manager(installed: &[&str], default_runtime: &str) -> (String, FakeManager) {
    let m = FakeManager::new(installed, default_runtime);
    let app = m.router();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, m)
}

/// A fake `darkpyonix` that appends one line per call (its arguments, space separated) to `log`.
/// It fails with output on `--fail-me`, and for a `--script` file that contains `FAIL`.
fn fake_cli(dir: &Path) -> (PathBuf, PathBuf) {
    let log = dir.join("cli.log");
    let bin = dir.join("darkpyonix");
    let script = format!(
        "#!/bin/sh\necho \"$*\" >> '{log}'\nfor a in \"$@\"; do\n  case \"$a\" in --fail-me) echo 'install exploded: disk full'; exit 3;; esac\ndone\nif [ \"$4\" = script ] && grep -q FAIL \"$6\" 2>/dev/null; then echo 'the script failed' >&2; exit 4; fi\nexit 0\n",
        log = log.display()
    );
    std::fs::write(&bin, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    (bin, log)
}

fn cli_calls(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log).map(|t| t.lines().map(String::from).collect()).unwrap_or_default()
}

struct Fx {
    client: WorkClient,
    _transport: Transport,
    _net: MemNetwork,
    state: PathBuf,
    root: PathBuf,
    log: PathBuf,
    _dir: tempfile::TempDir,
}

/// A node with a state dir, the fake CLI, and `source` as its manager.
async fn start_node(source: ManagerSource) -> Fx {
    start_node_with_cli(source, None).await.0
}

/// [`start_node`] with `cli` (a shell script body, which gets `$LOG` and `$GATE` in its
/// environment) as the DarkPyonix CLI instead of [`fake_cli`] when given; also answers the node.
async fn start_node_with_cli(source: ManagerSource, cli: Option<&str>) -> (Fx, Node) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let state = base.join("state");
    let root = base.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (bin, log) = match cli {
        None => fake_cli(&base),
        Some(body) => {
            let log = base.join("cli.log");
            let bin = base.join("darkpyonix");
            let script = format!(
                "#!/bin/sh\nLOG='{log}'\nGATE='{gate}'\n{body}\n",
                log = log.display(),
                gate = base.join("gate").display()
            );
            std::fs::write(&bin, script).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            (bin, log)
        }
    };
    let node = node_with(&state, &root, source, &bin);
    let answer = node.clone();
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(ember_node::work::serve(&node_t, node, gate).unwrap());
    let client = WorkClient::new(Dialer::new(server_t), node_t.peer_id());
    (Fx { client, state, root, log, _transport: node_t, _net: net, _dir: dir }, answer)
}

fn node_with(state: &Path, root: &Path, source: ManagerSource, bin: &Path) -> Node {
    let mut cfg = NodeConfig::new(TOKEN, vec![root.to_path_buf()]);
    cfg.state_dir = Some(state.to_path_buf());
    Node::with_editor(cfg, Arc::new(EditorRelays::new(source))).unwrap().with_darkpyonix_bin(bin)
}

fn settings(v: Value) -> NodeEditorSettings {
    serde_json::from_value(v).unwrap()
}

/// FR-W7a: a runtime the manager does not list is installed through the CLI (OSE from the pinned
/// release) and selected, then the presets go to the manager in one PUT; every field is applied,
/// and the node keeps the settings and the report (0600).
#[tokio::test]
async fn fr_w7a_node_installs_a_missing_ose_and_applies_the_presets() {
    let (url, m) = start_manager(&[], "").await;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;
    let s = settings(json!({
        "editor_server": "code_ose",
        "extensions": [{ "id": "redhat.vscode-yaml", "version": "1.2.3" }, { "id": "ms-python.python" }],
        "theme": "DarkPyonix Dark",
        "settings": { "editor.fontSize": 14 }
    }));
    let report = f.client.put_editor_settings(&s).await.unwrap();
    assert!(report.all_applied(), "{report:?}");
    assert!(report.applied_at > 0);
    assert_eq!(
        cli_calls(&f.log),
        [format!("editor install --runtime ose --release {OSE_RELEASE}"), "editor use ose".to_string()]
    );
    let presets = m.presets.lock().unwrap().clone();
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].0, "ose");
    assert_eq!(
        presets[0].1,
        json!({
            "extensions": [{ "id": "redhat.vscode-yaml", "version": "1.2.3" }, { "id": "ms-python.python" }],
            "theme": "DarkPyonix Dark",
            "settings": { "editor.fontSize": 14 }
        })
    );

    // The node keeps what it got and the report, and answers both.
    let state = f.client.editor_settings().await.unwrap();
    assert_eq!(state.settings.as_ref(), Some(&s));
    assert_eq!(state.applied.as_ref(), Some(&report));
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(f.state.join(SETTINGS_FILE)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let kept: Value = serde_json::from_slice(&std::fs::read(f.state.join(SETTINGS_FILE)).unwrap()).unwrap();
    assert_eq!(kept["settings"]["theme"], "DarkPyonix Dark");
    assert_eq!(kept["applied"]["fields"]["theme"]["applied"], true);

    // The exact report JSON: four fields, no reason on an applied one.
    let v = serde_json::to_value(&state).unwrap();
    assert_eq!(v["applied"]["fields"], json!({
        "editor_server": { "applied": true }, "extensions": { "applied": true },
        "theme": { "applied": true }, "settings": { "applied": true }
    }));
}

/// FR-W7a: an installed runtime that is already the default is not installed or selected again;
/// one that is installed but not the default is selected.
#[tokio::test]
async fn fr_w7a_node_does_not_reinstall_an_installed_runtime() {
    let (url, m) = start_manager(&["ose", "vsc"], "ose").await;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;
    let report = f.client.put_editor_settings(&settings(json!({ "editor_server": "code_ose", "theme": "T" }))).await.unwrap();
    assert!(report.all_applied(), "{report:?}");
    assert!(cli_calls(&f.log).is_empty(), "{:?}", cli_calls(&f.log));
    assert_eq!(m.presets.lock().unwrap().len(), 1);

    let report = f
        .client
        .put_editor_settings(&settings(json!({ "editor_server": "vscode", "vscode_license_accepted": true })))
        .await
        .unwrap();
    assert!(report.all_applied(), "{report:?}");
    assert_eq!(cli_calls(&f.log), ["editor use vsc"]);
}

/// FR-W7a, FR-W6: VS Code is installed only with the licence accepted (else the editor server
/// field fails with that reason and the presets are not sent). Its presets carry the server's
/// extension set like every runtime (owner, 2026-11-30; core #173), and every field applies.
#[tokio::test]
async fn fr_w6_node_vscode_needs_the_licence_and_gets_the_extension_set() {
    let (url, m) = start_manager(&[], "").await;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;

    let report = f.client.put_editor_settings(&settings(json!({ "editor_server": "vscode", "theme": "T" }))).await.unwrap();
    assert!(!report.fields.editor_server.applied);
    assert_eq!(report.fields.editor_server.reason.as_deref(), Some(VSC_LICENCE));
    assert_eq!(report.fields.theme.reason.as_deref(), Some(NOT_READY));
    assert!(cli_calls(&f.log).is_empty());
    assert!(m.presets.lock().unwrap().is_empty(), "presets were sent to a runtime that is not there");

    let s = settings(json!({
        "editor_server": "vscode", "vscode_license_accepted": true,
        "extensions": [{ "id": THEME_EXTENSION }, { "id": "redhat.vscode-yaml" }], "theme": "T"
    }));
    let report = f.client.put_editor_settings(&s).await.unwrap();
    assert!(report.all_applied(), "{report:?}");
    assert_eq!(cli_calls(&f.log), ["editor install --runtime vsc --accept-server-license-terms", "editor use vsc"]);
    let presets = m.presets.lock().unwrap().clone();
    assert_eq!(presets.len(), 1, "{presets:?}");
    assert_eq!(presets[0].0, "vsc");
    assert_eq!(presets[0].1["extensions"], json!([{ "id": THEME_EXTENSION }, { "id": "redhat.vscode-yaml" }]));
}

/// FR-W7a: the owner's script is written to `<state dir>/editor-script.sh` (0700) and installed
/// with `--runtime script --script <file>`; a changed script is installed again; a CLI failure is
/// the editor server field's reason with the tail of the CLI's output.
#[tokio::test]
async fn fr_w7a_node_manual_script_is_written_and_installed() {
    let (url, m) = start_manager(&[], "").await;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;
    let script = "#!/bin/sh\nexec code serve-web \"$@\"\n";
    let report = f.client.put_editor_settings(&settings(json!({ "editor_server": "manual_script", "script": script }))).await.unwrap();
    assert!(report.all_applied(), "{report:?}");
    let file = f.state.join(SCRIPT_FILE);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), script);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(
        cli_calls(&f.log),
        [format!("editor install --runtime script --script {}", file.display()), "editor use script".to_string()]
    );
    assert_eq!(m.presets.lock().unwrap().last().unwrap().0, "script");

    // Installed now: the same script is not installed again, a changed one is.
    m.installed.lock().unwrap().push("script".into());
    *m.default_runtime.lock().unwrap() = "script".into();
    let before = cli_calls(&f.log).len();
    let report = f.client.put_editor_settings(&settings(json!({ "editor_server": "manual_script", "script": script }))).await.unwrap();
    assert!(report.all_applied(), "{report:?}");
    assert_eq!(cli_calls(&f.log).len(), before);
    let report = f
        .client
        .put_editor_settings(&settings(json!({ "editor_server": "manual_script", "script": "#!/bin/sh\nFAIL\n" })))
        .await
        .unwrap();
    let reason = report.fields.editor_server.reason.clone().unwrap_or_default();
    assert!(!report.fields.editor_server.applied, "{report:?}");
    assert!(reason.contains("the script failed"), "{reason}");
    assert_eq!(report.fields.extensions.reason.as_deref(), Some(NOT_READY));
}

/// FR-W7a: an extension the manager cannot install (422 `extension_failed`) fails the extensions
/// field with the manager's message and the CLI output; the theme and settings are sent again
/// without the extensions and apply.
#[tokio::test]
async fn fr_w7a_node_reports_a_failed_extension_with_its_reason() {
    let (url, m) = start_manager(&["ose"], "ose").await;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;
    let s = settings(json!({ "editor_server": "code_ose", "extensions": [{ "id": "fail.ext" }], "theme": "T" }));
    let report = f.client.put_editor_settings(&s).await.unwrap();
    assert!(report.fields.editor_server.applied);
    assert!(!report.fields.extensions.applied);
    let reason = report.fields.extensions.reason.clone().unwrap();
    assert!(reason.contains("fail.ext was not installed") && reason.contains("not found"), "{reason}");
    assert!(report.fields.theme.applied && report.fields.settings.applied, "{report:?}");
    let presets = m.presets.lock().unwrap().clone();
    assert_eq!(presets.len(), 2);
    assert!(presets[1].1.get("extensions").is_none());
    assert_eq!(presets[1].1["theme"], "T");
}

/// FR-W7a: with no manager every field fails with the reason that says so, and an unreachable
/// manager gives every field its reason too.
#[tokio::test]
async fn fr_w7a_node_without_a_manager_reports_every_field() {
    let f = start_node(ManagerSource::none()).await;
    let report = f.client.put_editor_settings(&settings(json!({ "editor_server": "code_ose" }))).await.unwrap();
    for field in [&report.fields.editor_server, &report.fields.extensions, &report.fields.theme, &report.fields.settings] {
        assert!(!field.applied);
        assert_eq!(field.reason.as_deref(), Some(NO_MANAGER));
    }
    assert!(cli_calls(&f.log).is_empty());

    let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone_url = format!("http://{}", gone.local_addr().unwrap());
    drop(gone);
    let f = start_node(ManagerSource::fixed(gone_url, MANAGER_TOKEN)).await;
    let report = f.client.put_editor_settings(&settings(json!({ "editor_server": "code_ose" }))).await.unwrap();
    assert!(!report.fields.theme.applied);
    assert!(report.fields.theme.reason.as_deref().unwrap().contains("연결할 수 없습니다"), "{report:?}");
}

/// Invalid settings are refused before reaching the CLI or the manager.
#[tokio::test]
async fn fr_w7a_node_refuses_a_bad_body() {
    let (url, m) = start_manager(&[], "").await;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;
    for bad in [
        json!({ "editor_server": "code_ose", "extensions": [{ "id": "../../etc" }] }),
        json!({ "editor_server": "code_ose", "extensions": [{ "id": "a.b", "version": "--force" }] }),
        json!({ "editor_server": "manual_script" }),
        json!({ "editor_server": "code_ose", "theme": "" }),
    ] {
        let error = f.client.put_editor_settings(&settings(bad)).await.unwrap_err();
        assert_eq!(error.code(), Some(RefusalCode::BadRequest), "{error}");
    }
    assert!(cli_calls(&f.log).is_empty());
    assert!(m.presets.lock().unwrap().is_empty());
    assert_eq!(*m.status_calls.lock().unwrap(), 0);
}

/// FR-W7a: a node started with settings in its state dir applies them again once the manager
/// answers, and keeps the new report.
#[tokio::test]
async fn fr_w7a_node_applies_the_kept_settings_again_at_start() {
    let (url, m) = start_manager(&["ose"], "ose").await;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let state = base.join("state");
    let root = base.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (bin, _log) = fake_cli(&base);
    let kept = EditorSettingsState {
        settings: Some(settings(json!({ "editor_server": "code_ose", "theme": "Kept Theme" }))),
        applied: None,
    };
    editor_settings::save(&state, &kept).unwrap();

    // Nothing kept: nothing to re-apply, and the manager has OSE, so nothing is installed.
    let empty = base.join("empty-state");
    let bare = node_with(&empty, &root, ManagerSource::fixed(url.clone(), MANAGER_TOKEN), &bin);
    let task = editor_settings::spawn_reapply_with(&bare, Duration::from_millis(20), WAIT);
    tokio::time::timeout(WAIT, task).await.expect("the start did not finish").unwrap();
    assert!(m.presets.lock().unwrap().is_empty());
    assert_eq!(bare.editor_settings().ose_install(), OseInstall::Idle);

    let node = node_with(&state, &root, ManagerSource::fixed(url, MANAGER_TOKEN), &bin);
    assert_eq!(node.editor_settings().state().settings.unwrap().editor_server, EditorServer::CodeOse);
    let task = editor_settings::spawn_reapply_with(&node, Duration::from_millis(20), WAIT);
    tokio::time::timeout(WAIT, task).await.expect("the re-apply did not finish").unwrap();
    let presets = m.presets.lock().unwrap().clone();
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].1["theme"], "Kept Theme");
    let report = node.editor_settings().state().applied.expect("a report after the re-apply");
    assert!(report.all_applied(), "{report:?}");
    assert_eq!(editor_settings::load(&state).unwrap().applied, Some(report));
}

/// FR-W7a: the start-up re-apply waits for a manager that does not answer yet.
#[tokio::test]
async fn fr_w7a_node_reapply_waits_for_the_manager() {
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let state = base.join("state");
    let root = base.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (bin, _log) = fake_cli(&base);
    editor_settings::save(
        &state,
        &EditorSettingsState { settings: Some(settings(json!({ "editor_server": "code_ose" }))), applied: None },
    )
    .unwrap();
    let node = node_with(&state, &root, ManagerSource::fixed(format!("http://{addr}"), MANAGER_TOKEN), &bin);
    let task = editor_settings::spawn_reapply_with(&node, Duration::from_millis(50), WAIT);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!task.is_finished(), "the re-apply did not wait for the manager");

    // The manager comes up on the same port.
    let m = FakeManager::new(&["ose"], "ose");
    let app = m.router();
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let deadline = Instant::now() + WAIT;
    while !task.is_finished() {
        assert!(Instant::now() < deadline, "the re-apply never ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(m.presets.lock().unwrap().len(), 1);
}

/// Settings for `server` that name `bytes` as the theme extension's VSIX, and that file.
fn with_theme_vsix(server: &str, bytes: &[u8]) -> (NodeEditorSettings, BundledVsix) {
    let mut s = settings(json!({
        "editor_server": server, "vscode_license_accepted": true,
        "extensions": [{ "id": THEME_EXTENSION }, { "id": "redhat.vscode-yaml" }],
        "theme": "DarkPyonix Dark"
    }));
    let vsix = BundledVsix::from_bytes(THEME_EXTENSION, bytes.to_vec());
    s.extensions[0].vsix = Some(vsix.sha256.clone());
    (s, vsix)
}

/// Sends `v` and then `s`, as the server does (SPEC FR-W6 (3)).
async fn send(f: &Fx, s: &NodeEditorSettings, v: &BundledVsix) -> ApplyReport {
    f.client.put_editor_vsix(&v.sha256, &v.data).await.unwrap();
    f.client.put_editor_settings(s).await.unwrap()
}

/// FR-W6 (3): the node stores the VSIX the server sent in the manager before the presets and
/// names it by SHA-256 in the theme extension's entry, for `vsc` and for `ose` alike.
#[tokio::test]
async fn fr_w6_node_uploads_the_vsix_and_names_it() {
    let (url, m) = start_manager(&["vsc", "ose"], "vsc").await;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;
    let bytes = b"PK fake theme vsix".to_vec();
    for (server, runtime) in [("vscode", "vsc"), ("code_ose", "ose")] {
        m.uploads.lock().unwrap().clear();
        m.presets.lock().unwrap().clear();
        let (s, v) = with_theme_vsix(server, &bytes);
        let sha = v.sha256.clone();
        let report = send(&f, &s, &v).await;
        assert!(report.all_applied(), "{runtime}: {report:?}");
        assert_eq!(*m.uploads.lock().unwrap(), std::slice::from_ref(&sha), "{runtime}");
        assert_eq!(m.vsix.lock().unwrap().get(&sha), Some(&bytes));
        let sent = m.presets.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{runtime}: {sent:?}");
        assert_eq!(sent[0].0, runtime);
        assert_eq!(
            sent[0].1["extensions"],
            json!([{ "id": THEME_EXTENSION, "vsix": sha }, { "id": "redhat.vscode-yaml" }]),
            "{runtime}"
        );
    }
    // The bytes are not kept in the node's state file; the presets name the stored file.
    let kept = std::fs::read_to_string(f.state.join(SETTINGS_FILE)).unwrap();
    assert!(!kept.contains("PK fake theme vsix"), "{kept}");
}

/// FR-W6 (core #173): a 422 `vsix_missing` (the manager lost the file) makes the node store the
/// VSIX again and send the presets once more; it applies.
#[tokio::test]
async fn fr_w6_node_stores_the_vsix_again_on_vsix_missing() {
    let (url, m) = start_manager(&["vsc"], "vsc").await;
    *m.forget_once.lock().unwrap() = true;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;
    let (s, v) = with_theme_vsix("vscode", b"theme bytes");
    let sha = v.sha256.clone();
    let report = send(&f, &s, &v).await;
    assert!(report.all_applied(), "{report:?}");
    assert_eq!(*m.uploads.lock().unwrap(), [sha.clone(), sha]);
    assert_eq!(m.presets.lock().unwrap().len(), 2, "one retry, no more");
}

/// FR-W6 (3): a VSIX whose bytes do not match its SHA-256 is refused and not kept; nothing reaches
/// the manager.
#[tokio::test]
async fn fr_w6_node_refuses_a_vsix_with_the_wrong_hash() {
    let (url, m) = start_manager(&["vsc"], "vsc").await;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;
    let (_, v) = with_theme_vsix("vscode", b"theme bytes");
    let error = f.client.put_editor_vsix(&v.sha256, b"other bytes").await.unwrap_err();
    assert_eq!(error.code(), Some(RefusalCode::BadRequest), "{error}");
    assert!(!kept_vsix(&f.state, &v.sha256).exists());
    assert!(m.uploads.lock().unwrap().is_empty());
}

/// FR-W6 (3): the node answers which of the named files it lacks: one it never got and one that
/// no longer matches its hash. A file marked `keep` goes to the state folder only, even over one
/// work frame (1 MiB); the manager gets it when the settings are applied.
#[tokio::test]
async fn fr_w6_node_tells_which_files_it_lacks() {
    let (url, m) = start_manager(&["ose"], "ose").await;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;
    let a = BundledVsix::from_bytes("a.b", vec![7; 3 * 1024 * 1024 + 1]);
    let b = BundledVsix::from_bytes("c.d", b"small".to_vec());
    let both = vec![a.sha256.clone(), b.sha256.clone()];
    assert_eq!(f.client.missing_editor_vsix(both.clone()).await.unwrap(), both);
    for v in [&a, &b] {
        f.client.put_editor_vsix(&v.sha256, &v.data).await.unwrap();
    }
    assert!(f.client.missing_editor_vsix(both.clone()).await.unwrap().is_empty());
    assert!(std::fs::read(kept_vsix(&f.state, &a.sha256)).unwrap() == a.data);
    assert!(m.uploads.lock().unwrap().is_empty(), "the manager got a file before the settings");
    std::fs::write(kept_vsix(&f.state, &b.sha256), b"flipped").unwrap();
    assert_eq!(f.client.missing_editor_vsix(both).await.unwrap(), [b.sha256]);
}

/// FR-W6 (4): when `code serve-web` was never started the manager answers the `vsc` presets
/// with 409 `editor_server_missing`. The node does not start VS Code or download anything: the
/// fields are pending (not failed) with the reason, and no launch or install is made. The next
/// VS Code launch through the node applies the kept settings right after it.
#[tokio::test]
async fn fr_w6_node_vsc_without_serve_web_is_pending_until_the_node_launches_it() {
    let (url, m) = start_manager(&["vsc"], "vsc").await;
    *m.serve_web_missing.lock().unwrap() = true;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;
    let (s, v) = with_theme_vsix("vscode", b"theme bytes");
    let sha = v.sha256.clone();
    let report = send(&f, &s, &v).await;
    assert!(report.fields.editor_server.applied, "{report:?}");
    for field in [&report.fields.extensions, &report.fields.theme, &report.fields.settings] {
        assert!(field.pending && !field.applied, "{report:?}");
        assert_eq!(field.reason.as_deref(), Some(VSC_PENDING));
    }
    assert!(m.launches.lock().unwrap().is_empty(), "the node started VS Code itself");
    assert!(cli_calls(&f.log).is_empty(), "the node ran the CLI: {:?}", cli_calls(&f.log));
    assert_eq!(m.presets.lock().unwrap().len(), 1);
    assert_eq!(*m.uploads.lock().unwrap(), std::slice::from_ref(&sha), "the VSIX is stored before the presets");

    // The VS Code target launches the node's editor server, `vsc`; the pending settings follow.
    let launch = f.client.ide_ose_for(&f.root, OseTarget::Vscode).await.unwrap();
    assert_eq!(launch.path, "/ide/vsc/");
    assert_eq!(*m.launches.lock().unwrap(), ["vsc"]);
    let deadline = Instant::now() + WAIT;
    let report = loop {
        let state = f.client.editor_settings().await.unwrap();
        if let Some(report) = state.applied.filter(|r| r.all_applied()) {
            break report;
        }
        assert!(Instant::now() < deadline, "the pending settings were not applied after the launch");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(!report.fields.theme.pending);
    let sent = m.presets.lock().unwrap().clone();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[1].0, "vsc");
    assert_eq!(sent[1].1["extensions"][0], json!({ "id": THEME_EXTENSION, "vsix": sha }));
    assert_eq!(sent[1].1["theme"], "DarkPyonix Dark");

    // Nothing waits now: another launch sends nothing.
    f.client.ide_ose_for(&f.root, OseTarget::Vscode).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(m.presets.lock().unwrap().len(), 2);
}

/// FR-W6 (5): a manager from before core #173 refuses the `vsc` presets (409 for extensions), and
/// every field is failed with its reason: the presets are not sent again without the extensions.
/// It has no VSIX route either, so an extension with a file is left out with that reason (3).
#[tokio::test]
async fn fr_w6_node_before_173_vsc_is_failed_without_a_partial_resend() {
    let (url, m) = start_manager(&["vsc"], "vsc").await;
    *m.before_173.lock().unwrap() = true;
    let f = start_node(ManagerSource::fixed(url, MANAGER_TOKEN)).await;

    let s = settings(json!({
        "editor_server": "vscode", "vscode_license_accepted": true,
        "extensions": [{ "id": THEME_EXTENSION }], "theme": "DarkPyonix Dark"
    }));
    let report = f.client.put_editor_settings(&s).await.unwrap();
    for field in [&report.fields.extensions, &report.fields.theme, &report.fields.settings] {
        assert!(!field.applied && !field.pending, "{report:?}");
        assert!(field.reason.as_deref().unwrap().contains("vsc takes no extensions"), "{report:?}");
    }
    assert_eq!(m.presets.lock().unwrap().len(), 1, "a part of the settings was resent");

    m.presets.lock().unwrap().clear();
    let (s, v) = with_theme_vsix("vscode", b"theme bytes");
    let report = send(&f, &s, &v).await;
    for field in [&report.fields.extensions, &report.fields.theme, &report.fields.settings] {
        assert!(!field.applied && !field.pending, "{report:?}");
    }
    assert!(report.fields.extensions.reason.as_deref().unwrap().contains("404"), "{report:?}");
    let sent = m.presets.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "a part of the settings was resent: {sent:?}");
    assert_eq!(sent[0].1["extensions"], json!([{ "id": "redhat.vscode-yaml" }]), "the theme was named without its VSIX");
    assert!(m.launches.lock().unwrap().is_empty());
}

/// Where the node keeps the VSIX with hash `sha` (SPEC FR-W6 (3)).
fn kept_vsix(state: &Path, sha: &str) -> PathBuf {
    state.join("editor").join("vsix").join(format!("{sha}.vsix"))
}

/// A node on `state` with the fake CLI in `base` and the manager at `url`.
fn node_on(base: &Path, state: &Path, url: &str) -> Node {
    let root = base.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (bin, _log) = fake_cli(base);
    node_with(state, &root, ManagerSource::fixed(url, MANAGER_TOKEN), &bin)
}

/// FR-W6 (3): the node keeps the VSIX it got in its state folder as `<sha256>.vsix` (0600) and
/// its saved settings keep only the hash. A new node on the same state folder (a node restart)
/// with a manager that lost every file (a manager restart) applies the settings again at start
/// and uploads the VSIX from disk, with no send from the server.
#[tokio::test]
async fn fr_w6_node_restart_uploads_the_kept_vsix_from_disk() {
    use std::os::unix::fs::PermissionsExt;
    let (url, m) = start_manager(&["ose"], "ose").await;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let state = base.join("state");
    let bytes = b"PK theme kept on disk".to_vec();
    let (s, v) = with_theme_vsix("code_ose", &bytes);
    let sha = v.sha256.clone();

    let first = node_on(&base, &state, &url);
    first.editor_settings().keep(&v).unwrap();
    let source = ManagerSource::fixed(url.clone(), MANAGER_TOKEN);
    let report = first.editor_settings().apply(&source, s).await;
    assert!(report.all_applied(), "{report:?}");
    let file = kept_vsix(&state, &sha);
    assert_eq!(std::fs::read(&file).unwrap(), bytes, "the VSIX is kept by its hash");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let kept = first.editor_settings().state().settings.unwrap();
    assert_eq!(kept.extensions[0].vsix.as_deref(), Some(sha.as_str()));
    let json = std::fs::read_to_string(state.join(SETTINGS_FILE)).unwrap();
    assert!(!json.contains("PK theme kept on disk"), "{json}");
    drop(first);

    // The manager restarts with nothing stored; the node restarts on the same state folder.
    m.vsix.lock().unwrap().clear();
    m.uploads.lock().unwrap().clear();
    m.presets.lock().unwrap().clear();
    let second = node_on(&base, &state, &url);
    let task = editor_settings::spawn_reapply_with(&second, Duration::from_millis(20), WAIT);
    tokio::time::timeout(WAIT, task).await.expect("the re-apply did not finish").unwrap();
    let report = second.editor_settings().state().applied.expect("a report after the re-apply");
    assert!(report.all_applied(), "{report:?}");
    assert_eq!(*m.uploads.lock().unwrap(), std::slice::from_ref(&sha), "the VSIX was not uploaded from disk");
    assert_eq!(m.vsix.lock().unwrap().get(&sha), Some(&bytes));
    let sent = m.presets.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].1["extensions"][0], json!({ "id": THEME_EXTENSION, "vsix": sha }));
}

/// FR-W6 (3): a re-apply without fresh bytes that meets 422 `vsix_missing` (the manager lost the
/// file after the upload) uploads the VSIX from disk again and sends the presets once more.
#[tokio::test]
async fn fr_w6_node_reuploads_from_disk_on_vsix_missing() {
    let (url, m) = start_manager(&["vsc"], "vsc").await;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let state = base.join("state");
    let node = node_on(&base, &state, &url);
    let source = ManagerSource::fixed(url, MANAGER_TOKEN);
    let (s, v) = with_theme_vsix("vscode", b"theme bytes on disk");
    let sha = v.sha256.clone();
    node.editor_settings().keep(&v).unwrap();
    assert!(node.editor_settings().apply(&source, s).await.all_applied());

    m.uploads.lock().unwrap().clear();
    m.presets.lock().unwrap().clear();
    *m.forget_once.lock().unwrap() = true;
    let report = node.editor_settings().reapply(&source).await.expect("settings are kept");
    assert!(report.all_applied(), "{report:?}");
    assert_eq!(*m.uploads.lock().unwrap(), [sha.clone(), sha.clone()], "stored, lost, stored again from disk");
    assert_eq!(m.presets.lock().unwrap().len(), 2, "one retry, no more");
    assert_eq!(m.vsix.lock().unwrap().get(&sha).map(Vec::as_slice), Some(&b"theme bytes on disk"[..]));
}

/// FR-W6 (3) (#1489): an extension whose kept VSIX no longer matches its hash, or is gone, is left
/// out and fails the extensions field with its id and reason; the other extensions, the theme and
/// the settings are applied. It is never named without its VSIX (that would install it from Open
/// VSX). Once the server sends the file again, everything applies.
#[tokio::test]
async fn fr_w6_node_leaves_out_an_extension_with_a_corrupt_or_missing_file() {
    let (url, m) = start_manager(&["ose"], "ose").await;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let state = base.join("state");
    let node = node_on(&base, &state, &url);
    let source = ManagerSource::fixed(url, MANAGER_TOKEN);
    let (s, v) = with_theme_vsix("code_ose", b"the real theme");
    node.editor_settings().keep(&v).unwrap();
    assert!(node.editor_settings().apply(&source, s.clone()).await.all_applied());
    let file = kept_vsix(&state, &v.sha256);

    std::fs::write(&file, b"flipped bits").unwrap();
    for word in ["손상", "없습니다"] {
        m.uploads.lock().unwrap().clear();
        m.presets.lock().unwrap().clear();
        let report = node.editor_settings().reapply(&source).await.unwrap();
        assert!(!report.fields.extensions.applied && !report.fields.extensions.pending, "{report:?}");
        let reason = report.fields.extensions.reason.clone().unwrap();
        assert!(reason.contains(THEME_EXTENSION) && reason.contains(word), "{reason}");
        assert!(report.fields.theme.applied && report.fields.settings.applied, "{report:?}");
        assert!(m.uploads.lock().unwrap().is_empty(), "a bad VSIX was uploaded");
        let sent = m.presets.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].1["extensions"], json!([{ "id": "redhat.vscode-yaml" }]));
        assert_eq!(sent[0].1["theme"], "DarkPyonix Dark");
        let _ = std::fs::remove_file(&file);
    }

    node.editor_settings().keep(&v).unwrap();
    let report = node.editor_settings().apply(&source, s).await;
    assert!(report.all_applied(), "{report:?}");
}

/// FR-W6 (3): after the settings are saved, a kept file no current setting names is removed, the
/// one they name stays.
#[tokio::test]
async fn fr_w6_node_prunes_kept_vsix_files_no_setting_names() {
    let (url, _m) = start_manager(&["ose"], "ose").await;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let state = base.join("state");
    let node = node_on(&base, &state, &url);
    let source = ManagerSource::fixed(url, MANAGER_TOKEN);
    let (old, old_v) = with_theme_vsix("code_ose", b"theme build 1");
    let old_sha = old_v.sha256.clone();
    node.editor_settings().keep(&old_v).unwrap();
    assert!(node.editor_settings().apply(&source, old).await.all_applied());
    assert!(kept_vsix(&state, &old_sha).exists());
    let stray = kept_vsix(&state, &"0".repeat(64));
    std::fs::write(&stray, b"left over").unwrap();

    let (new, new_v) = with_theme_vsix("code_ose", b"theme build 2");
    let new_sha = new_v.sha256.clone();
    node.editor_settings().keep(&new_v).unwrap();
    assert!(node.editor_settings().apply(&source, new).await.all_applied());
    let left: Vec<String> = std::fs::read_dir(state.join("editor").join("vsix"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, [format!("{new_sha}.vsix")]);

    // Settings that name no VSIX leave no file.
    let plain = settings(json!({ "editor_server": "code_ose", "theme": "T" }));
    assert!(node.editor_settings().apply(&source, plain).await.all_applied());
    assert_eq!(std::fs::read_dir(state.join("editor").join("vsix")).unwrap().count(), 0);
}

/// SPEC FR-W4 step 6 (`INTENT.md` D65): a node whose manager has no OSE installs the pinned
/// release on first start with no editor settings ever sent, once even when the start runs twice;
/// while it runs the Ember target's refusal says it is being installed, and afterwards the state
/// is `Installed`.
#[tokio::test]
async fn fr_w4_first_start_installs_a_missing_ose_once_and_reports_installing() {
    let (url, m) = start_manager(&[], "").await;
    // The CLI logs its arguments, then waits while the gate file exists.
    let cli = "echo \"$*\" >> \"$LOG\"\nwhile [ -e \"$GATE\" ]; do sleep 0.05; done\nexit 0";
    let (f, node) = start_node_with_cli(ManagerSource::fixed(url, MANAGER_TOKEN), Some(cli)).await;
    let gate = f.log.with_file_name("gate");
    std::fs::write(&gate, b"").unwrap();
    assert!(node.editor_settings().state().settings.is_none(), "no settings were sent");

    let first = editor_settings::spawn_reapply_with(&node, Duration::from_millis(20), WAIT);
    let second = editor_settings::spawn_reapply_with(&node, Duration::from_millis(20), WAIT);
    let deadline = Instant::now() + WAIT;
    while cli_calls(&f.log).is_empty() {
        assert!(Instant::now() < deadline, "the install never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(node.editor_settings().ose_install(), OseInstall::Installing);
    let e = f.client.ide_ose(&f.root).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::OseNotInstalled));
    assert!(e.to_string().contains("OSE is being installed on this computer"), "{e}");
    assert_eq!(*m.launches.lock().unwrap(), ["ose"]);

    std::fs::remove_file(&gate).unwrap();
    tokio::time::timeout(WAIT, first).await.expect("the start did not finish").unwrap();
    tokio::time::timeout(WAIT, second).await.expect("the second start did not finish").unwrap();
    assert_eq!(node.editor_settings().ose_install(), OseInstall::Installed);
    assert_eq!(
        cli_calls(&f.log),
        [format!("editor install --runtime ose --release {OSE_RELEASE}")],
        "one install, never two"
    );
}

/// SPEC FR-W4 step 6 (`INTENT.md` D65): a failed first-start install is kept with its reason,
/// is not retried by itself (not by the kept OSE settings either), and the Ember target's
/// refusal names the reason and the explicit install command.
#[tokio::test]
async fn fr_w4_first_start_install_failure_keeps_the_explicit_command() {
    let (url, _m) = start_manager(&[], "").await;
    let cli = "echo \"$*\" >> \"$LOG\"\necho 'install exploded: disk full'\nexit 3";
    let (f, node) = start_node_with_cli(ManagerSource::fixed(url.clone(), MANAGER_TOKEN), Some(cli)).await;
    // Settings for OSE are kept, as after an earlier send from the server.
    let source = ManagerSource::fixed(url, MANAGER_TOKEN);
    let _ = node.editor_settings().apply(&source, settings(json!({ "editor_server": "code_ose" }))).await;
    std::fs::remove_file(&f.log).unwrap();

    let task = editor_settings::spawn_reapply_with(&node, Duration::from_millis(20), WAIT);
    tokio::time::timeout(WAIT, task).await.expect("the start did not finish").unwrap();
    let OseInstall::Failed(reason) = node.editor_settings().ose_install() else {
        panic!("the install did not fail: {:?}", node.editor_settings().ose_install());
    };
    assert!(reason.contains("disk full"), "{reason}");
    let report = node.editor_settings().state().applied.unwrap();
    assert!(report.fields.editor_server.reason.as_deref().is_some_and(|r| r.contains("disk full")), "{report:?}");
    assert_eq!(report.fields.theme.reason.as_deref(), Some(NOT_READY));

    let again = editor_settings::spawn_reapply_with(&node, Duration::from_millis(20), WAIT);
    tokio::time::timeout(WAIT, again).await.expect("the second start did not finish").unwrap();
    assert_eq!(
        cli_calls(&f.log),
        [format!("editor install --runtime ose --release {OSE_RELEASE}")],
        "a failed install is not retried by itself"
    );

    let e = f.client.ide_ose(&f.root).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::OseNotInstalled));
    let text = e.to_string();
    assert!(text.contains("OSE is not installed on this computer"), "{text}");
    assert!(text.contains("the install at start failed"), "{text}");
    assert!(text.contains("disk full"), "{text}");
    assert!(text.contains(&format!("darkpyonix editor install --runtime ose --release {OSE_RELEASE}")), "{text}");
}

/// SPEC FR-W4 step 6: a manager that lists OSE gets no install at start.
#[tokio::test]
async fn fr_w4_first_start_does_not_install_an_ose_the_manager_has() {
    let (url, m) = start_manager(&["ose"], "ose").await;
    let (f, node) = start_node_with_cli(ManagerSource::fixed(url, MANAGER_TOKEN), None).await;
    let task = editor_settings::spawn_reapply_with(&node, Duration::from_millis(20), WAIT);
    tokio::time::timeout(WAIT, task).await.expect("the start did not finish").unwrap();
    assert!(cli_calls(&f.log).is_empty(), "{:?}", cli_calls(&f.log));
    assert_eq!(node.editor_settings().ose_install(), OseInstall::Idle);
    f.client.ide_ose(&f.root).await.unwrap();
    assert_eq!(*m.launches.lock().unwrap(), ["ose"]);
}
