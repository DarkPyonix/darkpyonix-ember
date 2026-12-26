//! An agent's runs (SPEC FR-L18.11, #1413).
//!
//! Every command the server carries out for an agent's tool (an ACP `terminal/create`, a Claude
//! Code Bash call through the `ember-exec` shim's bridge, a Codex `process/start`) is recorded as
//! one run: its command, folder, start, end, exit and output. A run is not a terminal: the command
//! still runs on pipes exactly as before, and the record only watches it.
//!
//! The record is `runs.db` (SQLite) in the data directory. Output is kept as one blob per run,
//! the last [`OUTPUT_CAP`] bytes, written at most [`FLUSH_EVERY`] after it arrived and in full when
//! the run ends. At open, a run still `running` was cut by a restart and becomes `interrupted`.
//!
//! | Method | Path | |
//! | ------ | ---- | - |
//! | GET    | `/api/sessions/{id}/runs` | the session's runs, newest first, at most [`LIST_LIMIT`] |
//! | GET (WS) | `/api/sessions/{id}/runs/{run}/attach` | read-only: `attached`, `output`*, `exit` |

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures::{SinkExt, StreamExt};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

use crate::session::Sessions;
use crate::store::now_ms;

/// Output bytes kept per run: the last 1 MiB.
pub const OUTPUT_CAP: usize = 1024 * 1024;
/// Sent before the kept bytes of a run whose earlier output was dropped.
pub const TRUNCATED_MARKER: &[u8] = b"[earlier output dropped: only the last 1 MiB is kept]\r\n";

/// The output frame a live reader gets where it fell behind and missed chunks.
pub const LAGGED_MARKER: &[u8] = b"[live output dropped: this reader fell behind]\r\n";
/// Runs a list answers.
pub const LIST_LIMIT: usize = 50;
/// Runs a session keeps; older ones are deleted when a new one starts.
pub const KEEP_PER_SESSION: usize = 200;
/// How far the stored output may lag the live output.
pub const FLUSH_EVERY: Duration = Duration::from_millis(500);
/// Live chunks a slow reader may fall behind before it misses some.
const LIVE_BACKLOG: usize = 4096;

/// Where a run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Exited,
    /// The server restarted while it ran.
    Interrupted,
}

impl RunState {
    fn as_str(self) -> &'static str {
        match self {
            RunState::Running => "running",
            RunState::Exited => "exited",
            RunState::Interrupted => "interrupted",
        }
    }

    fn parse(s: &str) -> RunState {
        match s {
            "running" => RunState::Running,
            "exited" => RunState::Exited,
            _ => RunState::Interrupted,
        }
    }
}

/// One run, as the list answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunInfo {
    pub id: String,
    pub session: String,
    /// The argv as given, or `[shell string]` for a command given as one string.
    pub command: Vec<String>,
    pub cwd: String,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub state: RunState,
    pub truncated: bool,
}

/// What a live reader hears.
#[derive(Debug, Clone)]
enum RunEvent {
    Output(Vec<u8>),
    End(RunInfo),
}

/// A running run's state in memory.
struct Live {
    info: RunInfo,
    output: Vec<u8>,
    dirty: bool,
    last_flush: Instant,
    tx: broadcast::Sender<RunEvent>,
}

/// The run record of this server.
pub struct Runs {
    db: Mutex<Connection>,
    live: Mutex<HashMap<String, Arc<Mutex<Live>>>>,
}

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS runs (
            id TEXT PRIMARY KEY,
            session TEXT NOT NULL,
            command TEXT NOT NULL,
            cwd TEXT NOT NULL,
            started_ms INTEGER NOT NULL,
            ended_ms INTEGER,
            exit_code INTEGER,
            signal INTEGER,
            state TEXT NOT NULL,
            truncated INTEGER NOT NULL DEFAULT 0,
            output BLOB NOT NULL DEFAULT x''
        );
        CREATE INDEX IF NOT EXISTS runs_session ON runs (session, started_ms);",
    )
}

const COLUMNS: &str = "id, session, command, cwd, started_ms, ended_ms, exit_code, signal, state, truncated";

fn row_info(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunInfo> {
    let command: String = row.get(2)?;
    let state: String = row.get(8)?;
    Ok(RunInfo {
        id: row.get(0)?,
        session: row.get(1)?,
        command: serde_json::from_str(&command).unwrap_or_default(),
        cwd: row.get(3)?,
        started_ms: row.get(4)?,
        ended_ms: row.get(5)?,
        exit_code: row.get(6)?,
        signal: row.get(7)?,
        state: RunState::parse(&state),
        truncated: row.get::<_, i64>(9)? != 0,
    })
}

/// Appends `data` to `output`, keeping the last [`OUTPUT_CAP`] bytes. True when bytes were dropped.
fn push_capped(output: &mut Vec<u8>, data: &[u8]) -> bool {
    output.extend_from_slice(data);
    if output.len() > OUTPUT_CAP {
        let cut = output.len() - OUTPUT_CAP;
        output.drain(..cut);
        return true;
    }
    false
}

/// The bytes a reader gets first: the marker for a truncated run, then the kept output.
fn readable(truncated: bool, output: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(output.len() + TRUNCATED_MARKER.len());
    if truncated {
        out.extend_from_slice(TRUNCATED_MARKER);
    }
    out.extend_from_slice(output);
    out
}

impl Runs {
    /// Opens (or creates) the record at `path`; runs left `running` become `interrupted`.
    pub fn open(path: &Path) -> anyhow::Result<Arc<Runs>> {
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;
        Self::from_conn(conn)
    }

    pub fn open_in_memory() -> anyhow::Result<Arc<Runs>> {
        Self::from_conn(Connection::open_in_memory()?)
    }

    fn from_conn(conn: Connection) -> anyhow::Result<Arc<Runs>> {
        migrate(&conn)?;
        conn.execute(
            "UPDATE runs SET state = 'interrupted', ended_ms = ?1 WHERE state = 'running'",
            params![now_ms()],
        )?;
        Ok(Arc::new(Runs { db: Mutex::new(conn), live: Mutex::new(HashMap::new()) }))
    }

    /// What records the runs of `session`.
    pub fn recorder(self: &Arc<Self>, session: &str) -> RunRecorder {
        RunRecorder { runs: self.clone(), session: session.to_string() }
    }

    /// The session's runs, newest first, at most [`LIST_LIMIT`].
    pub fn list(&self, session: &str) -> anyhow::Result<Vec<RunInfo>> {
        let db = self.db.lock().unwrap();
        let mut stmt = db.prepare(&format!(
            "SELECT {COLUMNS} FROM runs WHERE session = ?1 ORDER BY started_ms DESC, rowid DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![session, LIST_LIMIT as i64], row_info)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The run `id` of `session` as a reader starts it ([`RunReader`]). `None` for an unknown
    /// run or another session's.
    fn reader(&self, session: &str, id: &str) -> anyhow::Result<Option<RunReader>> {
        let live = self.live.lock().unwrap().get(id).cloned();
        if let Some(live) = live {
            let l = live.lock().unwrap();
            if l.info.session != session {
                return Ok(None);
            }
            // Under the run's lock, so no chunk falls between the copy and the subscription.
            return Ok(Some((l.info.clone(), readable(l.info.truncated, &l.output), Some(l.tx.subscribe()))));
        }
        let db = self.db.lock().unwrap();
        let found = db
            .query_row(
                &format!("SELECT {COLUMNS}, output FROM runs WHERE id = ?1 AND session = ?2"),
                params![id, session],
                |row| Ok((row_info(row)?, row.get::<_, Vec<u8>>(10)?)),
            )
            .optional()?;
        Ok(found.map(|(info, output)| {
            let first = readable(info.truncated, &output);
            (info, first, None)
        }))
    }

    /// The stored output of run `id` (tests of the places that record runs).
    #[cfg(test)]
    pub(crate) fn output_for_test(&self, id: &str) -> Vec<u8> {
        self.db
            .lock()
            .unwrap()
            .query_row("SELECT output FROM runs WHERE id = ?1", params![id], |row| row.get(0))
            .unwrap_or_default()
    }

    fn insert(&self, info: &RunInfo) -> anyhow::Result<()> {
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO runs (id, session, command, cwd, started_ms, state) VALUES (?1, ?2, ?3, ?4, ?5, 'running')",
            params![info.id, info.session, serde_json::to_string(&info.command)?, info.cwd, info.started_ms],
        )?;
        // The session keeps its newest KEEP_PER_SESSION runs.
        db.execute(
            "DELETE FROM runs WHERE session = ?1 AND id NOT IN
                (SELECT id FROM runs WHERE session = ?1 ORDER BY started_ms DESC, rowid DESC LIMIT ?2)",
            params![info.session, KEEP_PER_SESSION as i64],
        )?;
        Ok(())
    }

    /// Writes the run's output and state.
    fn store(&self, l: &Live) {
        let db = self.db.lock().unwrap();
        let r = db.execute(
            "UPDATE runs SET output = ?2, truncated = ?3, ended_ms = ?4, exit_code = ?5, signal = ?6, state = ?7 WHERE id = ?1",
            params![
                l.info.id,
                l.output,
                l.info.truncated as i64,
                l.info.ended_ms,
                l.info.exit_code,
                l.info.signal,
                l.info.state.as_str()
            ],
        );
        if let Err(e) = r {
            tracing::warn!(run = %l.info.id, "storing a run failed: {e}");
        }
    }

    fn flush_if_dirty(&self, live: &Mutex<Live>) {
        let mut l = live.lock().unwrap();
        if l.dirty {
            l.dirty = false;
            l.last_flush = Instant::now();
            self.store(&l);
        }
    }
}

/// Records the runs of one session. Cloned into every place that runs an agent's command.
#[derive(Clone)]
pub struct RunRecorder {
    runs: Arc<Runs>,
    session: String,
}

impl std::fmt::Debug for RunRecorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunRecorder").field("session", &self.session).finish()
    }
}

impl RunRecorder {
    /// The session whose runs this records.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// A new run of `command` in `cwd`, started now.
    pub fn start(&self, command: Vec<String>, cwd: &str) -> RunWriter {
        let info = RunInfo {
            id: uuid::Uuid::new_v4().to_string(),
            session: self.session.clone(),
            command,
            cwd: cwd.to_string(),
            started_ms: now_ms(),
            ended_ms: None,
            exit_code: None,
            signal: None,
            state: RunState::Running,
            truncated: false,
        };
        if let Err(e) = self.runs.insert(&info) {
            tracing::warn!(session = %self.session, "recording a run failed: {e}");
        }
        let (tx, _) = broadcast::channel(LIVE_BACKLOG);
        let id = info.id.clone();
        let live = Arc::new(Mutex::new(Live { info, output: Vec::new(), dirty: false, last_flush: Instant::now(), tx }));
        self.runs.live.lock().unwrap().insert(id, live.clone());
        // Output that stops arriving is still stored within FLUSH_EVERY.
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let (runs, weak) = (Arc::downgrade(&self.runs), Arc::downgrade(&live));
            rt.spawn(async move {
                loop {
                    tokio::time::sleep(FLUSH_EVERY).await;
                    let (Some(runs), Some(live)) = (runs.upgrade(), weak.upgrade()) else { return };
                    if live.lock().unwrap().info.state != RunState::Running {
                        return;
                    }
                    runs.flush_if_dirty(&live);
                }
            });
        }
        RunWriter { runs: self.runs.clone(), live, ended: AtomicBool::new(false) }
    }
}

/// One run being recorded. [`RunWriter::exit`] ends it; dropped without one, it ends with no
/// exit code (its stream broke).
pub struct RunWriter {
    runs: Arc<Runs>,
    live: Arc<Mutex<Live>>,
    ended: AtomicBool,
}

impl RunWriter {
    /// The run's id.
    pub fn id(&self) -> String {
        self.live.lock().unwrap().info.id.clone()
    }

    /// Output the command wrote (stdout or stderr), in arrival order.
    pub fn output(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut l = self.live.lock().unwrap();
        if push_capped(&mut l.output, data) {
            l.info.truncated = true;
        }
        l.dirty = true;
        let _ = l.tx.send(RunEvent::Output(data.to_vec()));
        if l.last_flush.elapsed() >= FLUSH_EVERY {
            l.dirty = false;
            l.last_flush = Instant::now();
            self.runs.store(&l);
        }
    }

    /// The command ended with `code` or by `signal`. Only the first end counts.
    pub fn exit(&self, code: Option<i32>, signal: Option<i32>) {
        if self.ended.swap(true, Ordering::SeqCst) {
            return;
        }
        let id = {
            let mut l = self.live.lock().unwrap();
            l.info.state = RunState::Exited;
            l.info.ended_ms = Some(now_ms());
            l.info.exit_code = code;
            l.info.signal = signal;
            l.dirty = false;
            self.runs.store(&l);
            let _ = l.tx.send(RunEvent::End(l.info.clone()));
            l.info.id.clone()
        };
        self.runs.live.lock().unwrap().remove(&id);
    }
}

impl Drop for RunWriter {
    fn drop(&mut self) {
        self.exit(None, None);
    }
}

// ---------------------------------------------------------------------------------------------
// Routes

/// What the attach socket sends.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum RunFrame {
    Attached { run: RunInfo },
    Output { #[serde(with = "ember_platform::types::b64")] data: Vec<u8> },
    Exit { code: Option<i32>, signal: Option<i32> },
    Refused { reason: &'static str },
}

/// A run as a reader starts it: its record, the bytes to show first and, while it runs, the live
/// chunks after them.
type RunReader = (RunInfo, Vec<u8>, Option<broadcast::Receiver<RunEvent>>);

#[derive(Clone)]
struct RouteState {
    runs: Arc<Runs>,
    sessions: Arc<Sessions>,
}

pub fn router(runs: Arc<Runs>, sessions: Arc<Sessions>) -> Router {
    Router::new()
        .route("/api/sessions/{id}/runs", get(list))
        .route("/api/sessions/{id}/runs/{run}/attach", get(attach))
        .with_state(RouteState { runs, sessions })
}

fn failure(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

/// `Ok` when the session exists; otherwise the status and message the route answers with
/// ([`failure`]).
fn known_session(s: &RouteState, id: &str) -> Result<(), (StatusCode, String)> {
    match s.sessions.store().session(id) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err((StatusCode::NOT_FOUND, format!("session {id} not found"))),
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))),
    }
}

async fn list(State(s): State<RouteState>, UrlPath(id): UrlPath<String>) -> Response {
    if let Err((code, msg)) = known_session(&s, &id) {
        return failure(code, msg);
    }
    match s.runs.list(&id) {
        Ok(runs) => Json(runs).into_response(),
        Err(e) => failure(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn attach(
    State(s): State<RouteState>,
    UrlPath((id, run)): UrlPath<(String, String)>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(code) = crate::api::origin::check_origin(&headers) {
        return failure(code, "origin not allowed");
    }
    if let Err((code, msg)) = known_session(&s, &id) {
        return failure(code, msg);
    }
    let found = match s.runs.reader(&id, &run) {
        Ok(Some(found)) => found,
        Ok(None) => return failure(StatusCode::NOT_FOUND, format!("run {run} not found")),
        Err(e) => return failure(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    ws.on_upgrade(move |socket| serve_reader(socket, found))
}

/// Sends a live run's events to one reader until the run ends. A reader that fell behind gets
/// [`LAGGED_MARKER`] where the chunks it missed were, never a silent gap.
async fn feed_live(mut rx: broadcast::Receiver<RunEvent>, out_tx: &tokio::sync::mpsc::UnboundedSender<RunFrame>) {
    loop {
        match rx.recv().await {
            Ok(RunEvent::Output(data)) => {
                let _ = out_tx.send(RunFrame::Output { data });
            }
            Ok(RunEvent::End(info)) => {
                let _ = out_tx.send(RunFrame::Exit { code: info.exit_code, signal: info.signal });
                break;
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let _ = out_tx.send(RunFrame::Output { data: LAGGED_MARKER.to_vec() });
            }
            Err(broadcast::error::RecvError::Closed) => {
                let _ = out_tx.send(RunFrame::Exit { code: None, signal: None });
                break;
            }
        }
    }
}

fn frame(f: &RunFrame) -> Message {
    Message::Text(serde_json::to_string(f).expect("serialisable").into())
}

async fn serve_reader(socket: WebSocket, (info, first, live): RunReader) {
    let (mut out, mut inp) = socket.split();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<RunFrame>();
    let ended = info.state != RunState::Running;
    let (code, signal) = (info.exit_code, info.signal);
    let _ = out_tx.send(RunFrame::Attached { run: info });
    if !first.is_empty() {
        let _ = out_tx.send(RunFrame::Output { data: first });
    }
    // Every client frame is refused: a run takes no input.
    let refuse = out_tx.clone();
    let up = async move {
        while let Some(Ok(msg)) = inp.next().await {
            match msg {
                Message::Close(_) => break,
                Message::Text(_) | Message::Binary(_) => {
                    let _ = refuse.send(RunFrame::Refused { reason: "read_only" });
                }
                _ => {}
            }
        }
    };
    let feed = async move {
        match live {
            None if ended => {
                let _ = out_tx.send(RunFrame::Exit { code, signal });
            }
            None => {}
            Some(rx) => feed_live(rx, &out_tx).await,
        }
    };
    let down = async move {
        while let Some(f) = out_rx.recv().await {
            let last = matches!(f, RunFrame::Exit { .. });
            if out.send(frame(&f)).await.is_err() || last {
                break;
            }
        }
        let _ = out.close().await;
    };
    // The feed ends after the exit frame is queued; the socket closes once it is sent.
    tokio::select! {
        _ = async { tokio::join!(feed, down) } => {}
        _ = up => {}
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn fr_l18_11_a_reader_that_fell_behind_gets_the_gap_marker() {
        let (tx, rx) = broadcast::channel(2);
        for chunk in [b"a".to_vec(), b"b".to_vec(), b"c".to_vec(), b"d".to_vec()] {
            tx.send(RunEvent::Output(chunk)).unwrap();
        }
        let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel();
        let reader = tokio::spawn(async move { super::feed_live(rx, &out_tx).await });
        drop(tx);
        reader.await.unwrap();
        let mut got = Vec::new();
        while let Ok(f) = out_rx.try_recv() {
            got.push(match f {
                super::RunFrame::Output { data } => data,
                super::RunFrame::Exit { code: None, signal: None } => b"<exit>".to_vec(),
                other => panic!("unexpected {other:?}"),
            });
        }
        assert_eq!(got, vec![super::LAGGED_MARKER.to_vec(), b"c".to_vec(), b"d".to_vec(), b"<exit>".to_vec()]);
    }

    use super::*;

    fn rec(runs: &Arc<Runs>) -> RunRecorder {
        runs.recorder("s1")
    }

    #[test]
    fn fr_l18_11_a_run_records_command_output_and_exit() {
        let runs = Runs::open_in_memory().unwrap();
        let w = rec(&runs).start(vec!["sh".into(), "-c".into(), "echo hi".into()], "/w");
        let id = w.id();
        w.output(b"hi\n");
        w.output(b"err\n");
        w.exit(Some(3), None);
        let list = runs.list("s1").unwrap();
        assert_eq!(list.len(), 1);
        let r = &list[0];
        assert_eq!((r.id.as_str(), r.cwd.as_str(), r.state), (id.as_str(), "/w", RunState::Exited));
        assert_eq!(r.command, vec!["sh", "-c", "echo hi"]);
        assert_eq!((r.exit_code, r.signal, r.truncated), (Some(3), None, false));
        assert!(r.ended_ms.is_some());
        let (_, first, live) = runs.reader("s1", &id).unwrap().unwrap();
        assert_eq!(first, b"hi\nerr\n", "stdout and stderr in arrival order");
        assert!(live.is_none(), "an ended run has no live tail");
        assert!(runs.reader("s2", &id).unwrap().is_none(), "another session's run is not found");
        assert!(runs.list("s2").unwrap().is_empty());
    }

    #[test]
    fn fr_l18_11_output_keeps_the_last_mib_with_the_marker() {
        let runs = Runs::open_in_memory().unwrap();
        let w = rec(&runs).start(vec!["yes".into()], "/w");
        let id = w.id();
        w.output(&vec![b'a'; OUTPUT_CAP]);
        w.output(b"tail");
        w.exit(Some(0), None);
        let (info, first, _) = runs.reader("s1", &id).unwrap().unwrap();
        assert!(info.truncated);
        assert!(first.starts_with(TRUNCATED_MARKER));
        assert_eq!(first.len(), TRUNCATED_MARKER.len() + OUTPUT_CAP);
        assert!(first.ends_with(b"atail"));
    }

    #[test]
    fn fr_l18_11_a_run_dropped_without_an_exit_ends_with_no_code() {
        let runs = Runs::open_in_memory().unwrap();
        drop(rec(&runs).start(vec!["x".into()], "/w"));
        let r = &runs.list("s1").unwrap()[0];
        assert_eq!((r.state, r.exit_code), (RunState::Exited, None));
    }

    #[test]
    fn fr_l18_11_a_restart_marks_a_running_run_interrupted_with_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.db");
        let runs = Runs::open(&path).unwrap();
        let w = rec(&runs).start(vec!["sleep".into(), "9".into()], "/w");
        let id = w.id();
        w.output(b"before");
        // Stored as it would be by the flush timer, then the server stops without an end.
        runs.flush_if_dirty(&w.live);
        std::mem::forget(w);
        drop(runs);
        let again = Runs::open(&path).unwrap();
        let r = &again.list("s1").unwrap()[0];
        assert_eq!((r.id.as_str(), r.state), (id.as_str(), RunState::Interrupted));
        assert!(r.ended_ms.is_some());
        let (_, first, _) = again.reader("s1", &id).unwrap().unwrap();
        assert_eq!(first, b"before");
    }

    #[test]
    fn fr_l18_11_a_session_keeps_its_newest_runs_and_lists_newest_first() {
        let runs = Runs::open_in_memory().unwrap();
        let mut ids = Vec::new();
        for i in 0..(KEEP_PER_SESSION + 3) {
            let w = rec(&runs).start(vec![format!("c{i}")], "/w");
            ids.push(w.id());
            w.exit(Some(0), None);
        }
        let list = runs.list("s1").unwrap();
        assert_eq!(list.len(), LIST_LIMIT);
        assert_eq!(list[0].id, *ids.last().unwrap(), "newest first");
        let count: i64 = runs.db.lock().unwrap().query_row("SELECT COUNT(*) FROM runs", [], |r| r.get(0)).unwrap();
        assert_eq!(count as usize, KEEP_PER_SESSION);
        assert!(runs.reader("s1", &ids[0]).unwrap().is_none(), "the oldest runs are gone");
    }

    #[tokio::test]
    async fn fr_l18_11_a_live_reader_gets_the_kept_output_then_the_tail_then_the_end() {
        let runs = Runs::open_in_memory().unwrap();
        let w = rec(&runs).start(vec!["x".into()], "/w");
        let id = w.id();
        w.output(b"one ");
        let (info, first, live) = runs.reader("s1", &id).unwrap().unwrap();
        assert_eq!(info.state, RunState::Running);
        assert_eq!(first, b"one ");
        let mut live = live.expect("a running run has a live tail");
        w.output(b"two");
        w.exit(Some(0), None);
        match live.recv().await.unwrap() {
            RunEvent::Output(d) => assert_eq!(d, b"two"),
            other => panic!("{other:?}"),
        }
        match live.recv().await.unwrap() {
            RunEvent::End(info) => assert_eq!(info.exit_code, Some(0)),
            other => panic!("{other:?}"),
        }
    }
}
