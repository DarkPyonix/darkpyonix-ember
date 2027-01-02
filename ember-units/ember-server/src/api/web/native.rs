//! The native build of a web screen (SPEC `FR-L41.5`, for `FR-L41.1`; #1243): the screen's folder
//! goes through the fixed translator (`ember-web-native`) and the project it writes is built here,
//! on the server's computer.
//!
//! | Method | Path | Body → Response |
//! | ------ | ---- | --------------- |
//! | GET    | `/api/web-native/{screen}?os=&arch=&page=` | → [`Answer`]: what goes in, the coverage report, why it cannot be built here, and the build |
//! | POST   | `/api/web-native/{screen}` | `{os, arch, page}` → 202 [`Answer`]; 409 with the reason's code |
//! | GET    | `/api/web-native/{screen}/app?os=&arch=&page=` | → the built program; 404 `not_built` |
//! | POST   | `/api/web-native/{screen}/page` | `{base, html}`, the page as a window captured it → 201 `{page}` |
//!
//! `page` names a captured page (`FR-L41.1` (4)) to build in place of the entry file; without it
//! the file is built. A captured page is kept in memory only, a screen's last one, and a name that
//! is gone is 404 `no_page`.
//!
//! `os` and `arch` are the asking device's, as Rust names them (`macos`, `aarch64`). One build runs
//! at a time. The program is kept under the hash of the project it was built from, so a page that
//! changed has no built app until it is built again.
//!
//! **What a build may see.** The project's build scripts are third-party code, so cargo gets the
//! variables of [`PASSED`] and nothing else of this server's environment, which can hold keys.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use ember_platform::os::{self, Os};
use ember_web_native::{Captured, Contents, Options, Report, Translation, RUST_VERSION};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::process::Command;

use super::{archive, fail, get_screen, internal, not_found, Source, Web, WebError};

/// The generated package and its program.
const PACKAGE: &str = "ember-web-app";
/// The longest a build may take, its first one with every crate included.
const BUILD_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// The longest a tool may take to say its version.
const TOOL_TIMEOUT: Duration = Duration::from_secs(20);
/// The largest captured page with the pictures in it.
pub(super) const MAX_PAGE_BYTES: usize = 16 * 1024 * 1024;
/// How much of the page's words an answer shows.
const SHOWN_WORDS: usize = 4000;
/// How much of cargo's output a failed build shows.
const SHOWN_LINES: usize = 20;
const SHOWN_CHARS: usize = 4000;

/// The environment a build gets. The Windows names are what rustc finds the linker and the SDK by.
const PASSED: &[&str] = &[
    "HOME", "USER", "LANG", "TMPDIR", "TEMP", "TMP", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN",
    "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "no_proxy", "SSL_CERT_FILE", "SSL_CERT_DIR",
    "DEVELOPER_DIR", "SDKROOT", "SystemRoot", "SystemDrive", "USERPROFILE", "APPDATA", "LOCALAPPDATA",
    "ProgramData", "ProgramFiles", "ProgramFiles(x86)", "PATHEXT", "ComSpec", "LIB", "INCLUDE",
];

/// Why this server cannot build the app, in the order it is looked at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Reason {
    /// `other_system`, `no_rust`, `old_rust` or `no_compiler`.
    pub code: &'static str,
    pub error: String,
}

/// Where a build stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Build {
    None,
    Building,
    Done,
    Failed { error: String },
}

#[derive(Debug, Serialize)]
struct Answer {
    contents: Shown,
    report: Report,
    reason: Option<Reason>,
    build: Build,
}

/// What goes into the app: [`Contents`] with the first [`SHOWN_WORDS`] characters of its text, and
/// how many there are.
#[derive(Debug, Serialize)]
struct Shown {
    title: String,
    text: String,
    chars: usize,
    images: usize,
}

impl From<Contents> for Shown {
    fn from(c: Contents) -> Self {
        Shown { title: c.title, chars: c.text.chars().count(), text: c.text.chars().take(SHOWN_WORDS).collect(), images: c.images }
    }
}

/// The app asked for: the device it is for, and the captured page it is built from.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Wanted {
    os: String,
    arch: String,
    page: Option<String>,
}

/// A page as a window captured it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PageBody {
    base: String,
    html: String,
}

/// The tools of this computer.
#[derive(Clone, Debug)]
pub struct Tools {
    os: Os,
    /// The folders programs are looked up in.
    path: Vec<PathBuf>,
}

impl Tools {
    /// `PATH`, then cargo's own folder: a server started by the system has a short `PATH`.
    pub fn from_env() -> Self {
        let mut path: Vec<PathBuf> =
            std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| PathBuf::from(h).join(".cargo"));
        path.extend(std::env::var_os("CARGO_HOME").map(PathBuf::from).or(home).map(|c| c.join("bin")));
        Self { os: os::current(), path }
    }

    /// The tools of `path` alone, for tests.
    pub fn in_folders(path: Vec<PathBuf>) -> Self {
        Self { os: os::current(), path }
    }

    fn find(&self, name: &str) -> Option<PathBuf> {
        let file = if self.os.is_windows() { format!("{name}.exe") } else { name.to_string() };
        self.path.iter().filter(|d| d.is_absolute()).map(|d| d.join(&file)).find(|p| p.is_file())
    }

    /// A program in the environment a build gets, and nothing else of this server's.
    fn command(&self, program: &FsPath) -> io::Result<Command> {
        let mut c = Command::new(program);
        c.env_clear();
        c.envs(PASSED.iter().filter_map(|name| Some((*name, std::env::var_os(name)?))));
        c.env("PATH", std::env::join_paths(&self.path).map_err(io::Error::other)?);
        c.stdin(Stdio::null()).kill_on_drop(true);
        Ok(c)
    }

    /// What `name args` prints, or `None` when it is missing, fails or does not answer.
    async fn says(&self, name: &str, args: &[&str]) -> Option<String> {
        let mut c = self.command(&self.find(name)?).ok()?;
        let out = tokio::time::timeout(TOOL_TIMEOUT, c.args(args).output()).await.ok()?.ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Why an app for `device` cannot be built on this computer.
    async fn reason(&self, wanted: &Wanted) -> Option<Reason> {
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let reason = |code, error| Some(Reason { code, error });
        if (wanted.os.as_str(), wanted.arch.as_str()) != (os, arch) {
            return reason(
                "other_system",
                format!("the server runs on {os} {arch} and builds apps for that system only, not for {} {}", wanted.os, wanted.arch),
            );
        }
        let (major, minor) = RUST_VERSION;
        let Some(version) = self.says("cargo", &["--version"]).await else {
            return reason("no_rust", format!("the server's computer has no working Rust: install Rust {major}.{minor} or newer there (https://rustup.rs)"));
        };
        if cargo_version(&version).is_none_or(|v| v < RUST_VERSION) {
            return reason("old_rust", format!("the server's computer has {}, and an app needs Rust {major}.{minor} or newer", version.trim()));
        }
        // Asking macOS's `cc` itself opens an install window when the tools are missing. On Windows
        // rustc looks the linker up in the registry, so a missing one shows in the build's output.
        let compiler = match self.os {
            Os::MacOs => Some(("xcode-select", "-p", "the Xcode command line tools (xcode-select --install)")),
            Os::Windows => None,
            _ => Some(("cc", "--version", "a C compiler (cc)")),
        };
        if let Some((name, arg, what)) = compiler {
            if self.says(name, &[arg]).await.is_none() {
                return reason("no_compiler", format!("the server's computer lacks {what}"));
            }
        }
        None
    }
}

/// `cargo 1.101.0 (...)` as `(1, 101)`.
fn cargo_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.strip_prefix("cargo ")?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// The end of a failed build's output.
fn shown(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let text = lines[lines.len().saturating_sub(SHOWN_LINES)..].join("\n");
    let skip = text.chars().count().saturating_sub(SHOWN_CHARS);
    text.chars().skip(skip).collect()
}

/// The hash of a generated project: every file's path and bytes.
fn key_of(t: &Translation) -> String {
    hash_of(t.files.iter().flat_map(|(path, data)| [path.as_bytes(), data.as_slice()]))
}

fn hash_of<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The builds of this server: one at a time, and the program each screen's last one made.
pub struct Builds {
    /// `project/` and `target/` of the running build, `apps/<screen>/<key>` of the finished ones.
    /// The target folder stays, because every app is built from the same crates.
    dir: PathBuf,
    tools: Tools,
    state: Mutex<Running>,
    /// Each screen's last captured page under its name.
    pages: Mutex<HashMap<String, (String, Captured)>>,
}

#[derive(Default)]
struct Running {
    /// The screen and the key being built.
    now: Option<(String, String)>,
    /// The key and the output of each screen's last failed build.
    failed: HashMap<String, (String, String)>,
}

impl Builds {
    pub fn new(dir: PathBuf, tools: Tools) -> Arc<Self> {
        Arc::new(Self { dir, tools, state: Mutex::default(), pages: Mutex::default() })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Running> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pages(&self) -> std::sync::MutexGuard<'_, HashMap<String, (String, Captured)>> {
        self.pages.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The captured page `name` of `screen`, when it is still its last one.
    fn page(&self, screen: &str, name: &str) -> Option<Captured> {
        self.pages().get(screen).filter(|(n, _)| n == name).map(|(_, page)| page.clone())
    }

    fn app(&self, screen: &str, key: &str) -> PathBuf {
        self.dir.join("apps").join(screen).join(key)
    }

    fn of(&self, screen: &str, key: &str) -> Build {
        let state = self.state();
        if state.now.as_ref().is_some_and(|(s, k)| s == screen && k == key) {
            return Build::Building;
        }
        if self.app(screen, key).is_file() {
            return Build::Done;
        }
        match state.failed.get(screen) {
            Some((k, error)) if k == key => Build::Failed { error: error.clone() },
            _ => Build::None,
        }
    }

    /// Starts building `t` for `screen`. The same build asked for again is the running or the
    /// finished one; another one is refused while a build runs.
    fn start(self: &Arc<Self>, screen: String, key: String, t: Translation) -> Result<(), WebError> {
        {
            let mut state = self.state();
            match &state.now {
                Some((s, k)) if *s == screen && *k == key => return Ok(()),
                Some(_) => return Err(fail(StatusCode::CONFLICT, "busy", "the server is building another app")),
                None if self.app(&screen, &key).is_file() => return Ok(()),
                None => {}
            }
            state.failed.remove(&screen);
            state.now = Some((screen.clone(), key.clone()));
        }
        let builds = self.clone();
        tokio::spawn(async move {
            let result = builds.build(&screen, &key, t).await;
            let mut state = builds.state();
            state.now = None;
            if let Err(error) = result {
                tracing::warn!("the native build of web screen {screen} failed");
                state.failed.insert(screen, (key, error));
            }
        });
        Ok(())
    }

    async fn build(&self, screen: &str, key: &str, t: Translation) -> Result<(), String> {
        let (project, target) = (self.dir.join("project"), self.dir.join("target"));
        let written = project.clone();
        tokio::task::spawn_blocking(move || {
            match std::fs::remove_dir_all(&written) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.to_string()),
                _ => {}
            }
            t.write_to(&written).map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())??;

        let cargo = self.tools.find("cargo").ok_or("cargo is gone")?;
        let mut c = self.tools.command(&cargo).map_err(|e| e.to_string())?;
        // Half the processors: agents and other people's sessions run on this computer too.
        let jobs = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1));
        c.env("CARGO_BUILD_JOBS", jobs.to_string()).current_dir(&project);
        c.args([OsStr::new("build"), "--release".as_ref(), "--locked".as_ref(), "--target-dir".as_ref(), target.as_os_str()]);
        let out = tokio::time::timeout(BUILD_TIMEOUT, c.output())
            .await
            .map_err(|_| format!("the build did not end within {} minutes", BUILD_TIMEOUT.as_secs() / 60))?
            .map_err(|e| format!("cargo did not start: {e}"))?;
        if !out.status.success() {
            return Err(shown(&String::from_utf8_lossy(&out.stderr)));
        }
        let made = target.join("release").join(format!("{PACKAGE}{}", std::env::consts::EXE_SUFFIX));
        let app = self.app(screen, key);
        tokio::task::spawn_blocking(move || keep(&made, &app)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
    }
}

/// Keeps the program `made` as `app`, whole or not at all, and drops the screen's older ones.
fn keep(made: &FsPath, app: &FsPath) -> io::Result<()> {
    let dir = app.parent().ok_or(io::ErrorKind::InvalidInput)?;
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::fs::create_dir_all(dir)?;
    let mut part = OsString::from(app);
    part.push(".part");
    std::fs::copy(made, &part)?;
    std::fs::rename(&part, app)
}

/// The computer, the folder and the entry page of a `files` screen.
fn files_of(w: &Web, id: &str) -> Result<(String, String, String), WebError> {
    match get_screen(w.store(), id).map_err(internal)?.ok_or_else(not_found)?.source {
        Source::Files { computer, root, entry } => Ok((computer, root, entry)),
        _ => Err(fail(StatusCode::CONFLICT, "needs_server", "needs_server")),
    }
}

/// The translation of a screen as its folder is now, of the captured page `page` when one is named.
async fn translated(w: &Web, id: &str, page: Option<&str>) -> Result<(Translation, String), WebError> {
    let (computer, root, entry) = files_of(w, id)?;
    let captured = match page {
        Some(name) => Some(w.native.page(id, name).ok_or_else(|| {
            fail(StatusCode::NOT_FOUND, "no_page", "the captured page is gone: capture it again")
        })?),
        None => None,
    };
    let tar = archive(w, &computer, &root).await?;
    tokio::task::spawn_blocking(move || {
        let t = ember_web_native::translate_tar(&tar, &Options { package: PACKAGE.into(), entry: Some(entry), captured })
            .map_err(|e| fail(StatusCode::UNPROCESSABLE_ENTITY, "not_translatable", e.to_string()))?;
        let key = key_of(&t);
        Ok((t, key))
    })
    .await
    .map_err(internal)?
}

/// Keeps the page a window captured, in place of the screen's last one, and answers its name.
pub(super) async fn page(State(w): State<Web>, Path(id): Path<String>, Json(b): Json<PageBody>) -> Result<Response, WebError> {
    files_of(&w, &id)?;
    let name = hash_of([b.base.as_bytes(), b.html.as_bytes()]);
    w.native.pages().insert(id, (name.clone(), Captured { base: b.base, html: b.html }));
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "page": name }))).into_response())
}

pub(super) async fn status(State(w): State<Web>, Path(id): Path<String>, Query(wanted): Query<Wanted>) -> Result<Response, WebError> {
    let (t, key) = translated(&w, &id, wanted.page.as_deref()).await?;
    let reason = w.native.tools.reason(&wanted).await;
    Ok(Json(Answer { contents: t.contents.into(), report: t.report, reason, build: w.native.of(&id, &key) }).into_response())
}

pub(super) async fn start(State(w): State<Web>, Path(id): Path<String>, Json(wanted): Json<Wanted>) -> Result<Response, WebError> {
    let (t, key) = translated(&w, &id, wanted.page.as_deref()).await?;
    if let Some(reason) = w.native.tools.reason(&wanted).await {
        return Err(fail(StatusCode::CONFLICT, reason.code, reason.error));
    }
    let (contents, report) = (t.contents.clone().into(), t.report.clone());
    w.native.start(id.clone(), key.clone(), t)?;
    Ok((StatusCode::ACCEPTED, Json(Answer { contents, report, reason: None, build: w.native.of(&id, &key) })).into_response())
}

pub(super) async fn app(State(w): State<Web>, Path(id): Path<String>, Query(wanted): Query<Wanted>) -> Result<Response, WebError> {
    let (_, key) = translated(&w, &id, wanted.page.as_deref()).await?;
    let not_built = || fail(StatusCode::NOT_FOUND, "not_built", "the screen's page as it is now has no built app");
    if wanted.os != std::env::consts::OS || wanted.arch != std::env::consts::ARCH {
        return Err(not_built());
    }
    match tokio::fs::read(w.native.app(&id, &key)).await {
        Ok(data) => Ok(([(header::CONTENT_TYPE, "application/octet-stream")], data).into_response()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(not_built()),
        Err(e) => Err(internal(e)),
    }
}

/// Forgets the built app and the captured page of a removed screen.
pub(super) async fn forget(w: &Web, id: &str) {
    w.native.pages().remove(id);
    w.native.state().failed.remove(id);
    let dir = w.native.dir.join("apps").join(id);
    if let Err(e) = tokio::fs::remove_dir_all(&dir).await {
        if e.kind() != io::ErrorKind::NotFound {
            tracing::warn!("the built app of web screen {id} stays: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l41_5_the_rust_version_is_read_from_cargo() {
        assert_eq!(cargo_version("cargo 1.101.0 (abc 2026-09-01)\n"), Some((1, 101)));
        assert_eq!(cargo_version("cargo 1.96.0-nightly"), Some((1, 96)));
        assert!(cargo_version("cargo 1.95.1").unwrap() < RUST_VERSION);
        assert_eq!(cargo_version("rustup: no default toolchain"), None);
    }

    #[test]
    fn fr_l41_5_a_failed_build_shows_the_end_of_its_output() {
        let text: String = (0..50).map(|n| format!("line {n}\n")).collect();
        let end = shown(&text);
        assert!(end.starts_with("line 30\n") && end.ends_with("line 49"), "{end}");
        assert_eq!(shown(&"가".repeat(SHOWN_CHARS + 5)).chars().count(), SHOWN_CHARS);
        assert_eq!(shown(""), "");
    }

    #[test]
    fn fr_l41_5_an_answer_shows_the_first_words_and_counts_all() {
        let shown = Shown::from(Contents { title: "T".into(), text: "가".repeat(SHOWN_WORDS + 5), images: 0 });
        assert_eq!((shown.text.chars().count(), shown.chars), (SHOWN_WORDS, SHOWN_WORDS + 5));
    }

    /// The answer the client reads (`ember-client/tests/fr_s21_web_wire.rs` decodes the same file).
    #[test]
    fn fr_l41_5_the_answer_is_the_shared_vector() {
        use ember_web_native::{Item, Kind, Verdict};
        let item = |kind, first: &[&str]| Item { kind, count: first.len(), first: first.iter().map(|s| s.to_string()).collect() };
        let answer = Answer {
            contents: Contents { title: "Dash".into(), text: "Seoul 42\nBusan 17".into(), images: 1 }.into(),
            report: Report {
                verdict: Verdict::Partial,
                items: vec![item(Kind::DroppedElement, &["canvas"]), item(Kind::ScriptLost, &["<script>", "onclick"])],
            },
            reason: Some(Reason { code: "no_rust", error: "no Rust".into() }),
            build: Build::Failed { error: "error: linking failed".into() },
        };
        let want: serde_json::Value = serde_json::from_str(include_str!("../../../vectors/web_native/answer.json")).unwrap();
        assert_eq!(serde_json::to_value(answer).unwrap(), want);
        assert_eq!(serde_json::to_value(Build::Done).unwrap(), serde_json::json!({ "state": "done" }));
    }

    /// The environment cargo gets is the list, so a key of this server never reaches a build script.
    #[test]
    fn fr_l41_5_no_ember_variable_reaches_a_build() {
        assert!(PASSED.iter().all(|n| !n.starts_with("EMBER") && !n.contains("TOKEN") && !n.contains("KEY")));
    }
}
