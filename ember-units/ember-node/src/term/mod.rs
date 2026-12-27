//! Persistent terminal sessions (SPEC §P, FR-P1 to FR-P9; design: `docs/design/TERMINALS.md`).
//!
//! Unlike an exec (`crate::work`), whose PTY is killed once its work is cancelled or left
//! detached past its grace period, a persistent session lives in a keeper process of the core
//! darkpyonix package (FR-P9): `darkpyonix term new` starts it, and it outlives this node, the
//! server and the manager. The node is one of the keeper's clients. It keeps what Ember adds on
//! top: the screen model for redraw on attach, the output ring with offsets (`FR-X9e`), input
//! order, control and the size policy (`FR-P4`), and its clients through terminal work
//! (`FR-X9b`, `crate::work`): the Ember editor, agents and people. VS Code's terminals are keepers too, attached by `vscode-darkpyonix`
//! directly, so they are in this list as well.
//!
//! - [`keeper`]: the `darkpyonix term` CLI and the keeper connection (core PROTOCOL §7).
//! - [`model`]: the node's own requests and events of a session, which terminal work maps to.
//! - [`screen`]: the terminal model (alacritty_terminal): snapshot on attach, 10,000 lines of
//!   scrollback.
//! - [`session`]: one session: its keeper link, clients, input order, control, size policy.
//!
//! Lifetimes: a session survives client disconnects and ember server and ember node restarts,
//! because its keeper does. When the node starts it lists the keepers and attaches to each; the
//! keeper replays its output ring, which rebuilds the screen. The node writes no terminal records.

pub mod keeper;
pub mod model;
pub mod screen;
pub mod session;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use ember_platform::types::PtySize;

use crate::jobs::{now_ms, Jobs, NodeEventKind, Removal};
use self::model::{TermCreateRequest, TermCreateResponse, TermInfo, TermListQuery, TermOrigin, TermState};

use self::keeper::{Announce, Cli, NewKeeper};
use self::session::{Session, TermRecord};

/// Finished (exited or lost) sessions kept in the listing; older ones are forgotten and
/// their keepers ended.
pub const MAX_FINISHED: usize = 100;
/// Finished sessions whose screen is kept for re-attach (a task's output, FR-P5).
pub const MAX_FINISHED_SCREENS: usize = 20;
pub const DEFAULT_SIZE: PtySize = PtySize { rows: 24, cols: 80 };
/// How often a listing looks for keepers made by others (VS Code, the CLI).
const SCAN_EVERY: Duration = Duration::from_secs(5);

/// What sessions share: the node event log.
pub struct Shared {
    events: Arc<Jobs>,
}

impl Shared {
    fn emit(&self, kind: NodeEventKind) {
        self.events.emit(kind);
    }
}

/// [`Terms::create`] refused a new session because [`Terms::set_max_running`] sessions are
/// already running (#474). The work receiver refuses the create with `Conflict`.
#[derive(Debug, thiserror::Error)]
#[error("terminal limit reached: {0} sessions are running; close one first")]
pub struct TermLimit(pub usize);

pub struct Terms {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// The most running sessions [`Terms::create`] allows; `usize::MAX` (the default) is no cap.
    max_running: std::sync::atomic::AtomicUsize,
    /// The finished sessions kept ([`Terms::set_max_finished`]).
    max_finished: std::sync::atomic::AtomicUsize,
    shared: Arc<Shared>,
    /// The DarkPyonix CLI that starts and lists keepers.
    cli: Mutex<Cli>,
    /// When the keepers were last listed.
    scanned: Mutex<Option<Instant>>,
}

impl Terms {
    /// The sessions of the keepers `cli` lists: running ones attach and come back with their
    /// screen, finished ones keep their output and exit until their keeper ends. The keepers are
    /// listed on the first lookup, not here, so a CLI set right after ([`Terms::set_cli`]) is
    /// the one that lists them.
    pub fn new(cli: Cli, events: Arc<Jobs>) -> Arc<Self> {
        let terms = Arc::new(Terms {
            sessions: Mutex::new(HashMap::new()),
            max_running: std::sync::atomic::AtomicUsize::new(usize::MAX),
            max_finished: std::sync::atomic::AtomicUsize::new(MAX_FINISHED),
            shared: Arc::new(Shared { events }),
            cli: Mutex::new(cli),
            scanned: Mutex::new(None),
        });
        let weak: Weak<Terms> = Arc::downgrade(&terms);
        let _ = std::thread::Builder::new().name("terms-housekeeping".into()).spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            let Some(t) = weak.upgrade() else { return };
            let all: Vec<_> = t.sessions.lock().unwrap().values().cloned().collect();
            for s in all {
                s.tick();
            }
            t.prune();
        });
        terms
    }

    /// Use `cli` as the DarkPyonix CLI from now on (tests, `Node::with_darkpyonix_bin`), before
    /// the first lookup.
    pub fn set_cli(&self, cli: Cli) {
        *self.cli.lock().unwrap() = cli;
        *self.scanned.lock().unwrap() = None;
    }

    fn cli(&self) -> Cli {
        self.cli.lock().unwrap().clone()
    }

    /// Attach to every keeper not yet known here (FR-P9: one list with VS Code's and the CLI's).
    fn scan(&self) {
        *self.scanned.lock().unwrap() = Some(Instant::now());
        let found = match self.cli().list() {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!("cannot list terminal keepers: {e:#}");
                return;
            }
        };
        for a in found {
            if self.sessions.lock().unwrap().contains_key(&a.term_id) {
                continue;
            }
            let rec = record_of(&a, true);
            match Session::start(self.shared.clone(), rec, &a.control) {
                Ok(s) => {
                    let mut sessions = self.sessions.lock().unwrap();
                    if sessions.contains_key(&a.term_id) {
                        s.close(); // created here meanwhile
                        continue;
                    }
                    tracing::info!(term = %a.term_id, state = %a.state, "attached to a terminal keeper");
                    if s.is_running() {
                        self.shared.emit(NodeEventKind::TermStarted { term: s.info() });
                    }
                    sessions.insert(a.term_id.clone(), s);
                }
                Err(e) => tracing::warn!(term = %a.term_id, "cannot attach to the terminal keeper: {e:#}"),
            }
        }
    }

    fn scan_if_due(&self) {
        let due = self.scanned.lock().unwrap().is_none_or(|t| t.elapsed() >= SCAN_EVERY);
        if due {
            self.scan();
        }
    }

    /// Forget the oldest finished sessions beyond [`Terms::set_max_finished`] and end their
    /// keepers, and drop screens beyond [`MAX_FINISHED_SCREENS`]. A keeper left running would be
    /// found and attached again by the next [`Terms::scan`], which restarts its idle time, so it
    /// would never end. A session is therefore forgotten only once its keeper has gone; one whose
    /// keeper does not end stays, and the next round tries again.
    fn prune(&self) {
        let mut finished: Vec<(u64, Arc<Session>)> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter_map(|s| s.finished_ms().map(|t| (t, s.clone())))
            .collect();
        finished.sort_by_key(|f| std::cmp::Reverse(f.0));
        let max = self.max_finished.load(std::sync::atomic::Ordering::SeqCst);
        for (i, (_, s)) in finished.iter().enumerate() {
            if i >= max {
                match s.remove_keeper() {
                    Ok(()) => {
                        self.sessions.lock().unwrap().remove(&s.id);
                    }
                    Err(e) => tracing::warn!(term = %s.id, "terminal keeper not ended, will try again: {e}"),
                }
            } else if i >= MAX_FINISHED_SCREENS {
                s.drop_screen();
            }
        }
    }

    /// Cap the number of running sessions (#474). A real node has no cap; the server's in-process
    /// local node sets one, so a client cannot start PTYs without bound.
    pub fn set_max_running(&self, max: usize) {
        self.max_running.store(max, std::sync::atomic::Ordering::SeqCst);
    }

    /// Keep at most `max` finished sessions ([`MAX_FINISHED`] unless a test sets fewer).
    pub fn set_max_finished(&self, max: usize) {
        self.max_finished.store(max, std::sync::atomic::Ordering::SeqCst);
    }

    /// Start a session (or return the running one with the same `key`). Fails with [`TermLimit`]
    /// when the cap is reached; returning a keyed running session is still allowed then.
    pub fn create(&self, req: &TermCreateRequest, cwd: PathBuf) -> anyhow::Result<TermCreateResponse> {
        // A keyed session of before a node restart is found before a second one is made.
        self.scan_if_due();
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(key) = &req.key {
            if let Some(s) = sessions.values().find(|s| s.is_running() && s.key().as_deref() == Some(key.as_str())) {
                return Ok(TermCreateResponse { created: false, term: s.info() });
            }
        }
        let max = self.max_running.load(std::sync::atomic::Ordering::SeqCst);
        if sessions.values().filter(|s| s.is_running()).count() >= max {
            return Err(TermLimit(max).into());
        }
        if req.env_clear {
            anyhow::bail!("a terminal cannot start from an empty environment: its keeper inherits the user's (FR-P9)");
        }
        let argv = req.program.as_ref().map(ember_platform::exec::argv).transpose()?;
        let size = req.size.filter(|s| s.rows > 0 && s.cols > 0).unwrap_or(DEFAULT_SIZE);
        let tags = keeper_tags(req);
        let announce = self.cli().create(&NewKeeper {
            argv: argv.as_deref(),
            cwd: &cwd,
            size,
            project: req.project.as_deref(),
            tags: &tags,
            env: &req.env,
        })?;
        let rec = record_of(&announce, false);
        let session = Session::start(self.shared.clone(), rec, &announce.control)?;
        let info = session.info();
        sessions.insert(announce.term_id.clone(), session);
        drop(sessions);
        tracing::info!(term = %announce.term_id, pid = ?info.pid, origin = info.origin.as_str(), "terminal session started");
        self.shared.emit(NodeEventKind::TermStarted { term: info.clone() });
        Ok(TermCreateResponse { created: true, term: info })
    }

    pub fn get(&self, id: &str) -> Option<Arc<Session>> {
        if let Some(s) = self.sessions.lock().unwrap().get(id).cloned() {
            return Some(s);
        }
        self.scan_if_due();
        self.sessions.lock().unwrap().get(id).cloned()
    }

    /// Sessions matching `q`, oldest first.
    pub fn list(&self, q: &TermListQuery) -> Vec<TermInfo> {
        self.scan_if_due();
        let all: Vec<_> = self.sessions.lock().unwrap().values().cloned().collect();
        let mut v: Vec<TermInfo> = all
            .iter()
            .map(|s| s.info())
            .filter(|i| q.project.as_ref().is_none_or(|p| i.project.as_ref() == Some(p)))
            .filter(|i| q.origin.is_none_or(|o| i.origin == o))
            .filter(|i| q.running.is_none_or(|r| (i.state == TermState::Running) == r))
            .filter(|i| q.session.as_ref().is_none_or(|s| i.session.as_ref() == Some(s)))
            .collect();
        v.sort_by_key(|i| i.created_ms);
        v
    }

    /// Signal a session. False if unknown.
    pub fn kill(&self, id: &str, signal: Option<i32>) -> bool {
        match self.get(id) {
            Some(s) => {
                s.kill(signal);
                true
            }
            None => false,
        }
    }

    /// Forget a finished session and end its keeper. When the keeper does not end, the session
    /// stays and the error says why.
    pub fn remove(&self, id: &str) -> std::io::Result<Removal> {
        let session = self.sessions.lock().unwrap().get(id).cloned();
        match session {
            Some(s) if s.is_running() => Ok(Removal::StillRunning),
            Some(s) => {
                s.remove_keeper()?;
                self.sessions.lock().unwrap().remove(id);
                Ok(Removal::Removed)
            }
            None => Ok(Removal::Unknown),
        }
    }
}

/// The node's metadata as keeper tags (FR-P9).
fn keeper_tags(req: &TermCreateRequest) -> BTreeMap<String, String> {
    let mut tags = BTreeMap::new();
    tags.insert(keeper::TAG_ORIGIN.to_string(), req.origin.as_str().to_string());
    if let Some(key) = &req.key {
        tags.insert(keeper::TAG_KEY.to_string(), key.clone());
    }
    if let Some(title) = &req.title {
        tags.insert(keeper::TAG_TITLE.to_string(), title.clone());
    }
    if let Some(session) = &req.session {
        tags.insert(keeper::TAG_SESSION.to_string(), session.clone());
    }
    for (name, value) in &req.tags {
        tags.insert(format!("{}{name}", keeper::TAG_PREFIX), value.clone());
    }
    tags
}

/// The tags `vscode-darkpyonix` puts on the keepers it makes (its New command and profile, tasks,
/// debuggees); a keeper with one of them and no `ember.origin` is VS Code's (SPEC FR-P9).
const VSCODE_TAGS: [&str; 3] = ["vscode.profile", "vscode.mode", "vscode.debug.kind"];

/// A session's record from its keeper's announce. A keeper with no `ember.origin` tag was made
/// outside Ember: by VS Code (one of [`VSCODE_TAGS`]) or by hand.
fn record_of(a: &Announce, adopted: bool) -> TermRecord {
    let tag = |k: &str| a.tags.get(k).cloned();
    let origin = tag(keeper::TAG_ORIGIN).and_then(|o| o.parse().ok()).unwrap_or_else(|| {
        if VSCODE_TAGS.iter().any(|k| a.tags.contains_key(*k)) { TermOrigin::IdeVscode } else { TermOrigin::User }
    });
    let tags = a
        .tags
        .iter()
        .filter_map(|(k, v)| k.strip_prefix(keeper::TAG_PREFIX).map(|k| (k.to_string(), v.clone())))
        .collect();
    let now = now_ms();
    let created = a.started_at.as_deref().and_then(keeper::parse_utc_ms).unwrap_or(now);
    let exited = a.state == "exited";
    // The keeper gives whole seconds. For a session made here that had ended by the time its keeper
    // answered, that would be before one that ended earlier in the same second, and the newest
    // finished session would be the one [`Terms::prune`] forgets: the node's own clock is used, as
    // for every end the node sees.
    let ended = if adopted {
        a.exit.as_ref().and_then(|e| e.at.as_deref()).and_then(keeper::parse_utc_ms)
    } else {
        None
    };
    let size = a.size.map(|s| PtySize { rows: s.rows, cols: s.cols }).filter(|s| s.rows > 0 && s.cols > 0);
    TermRecord {
        id: a.term_id.clone(),
        key: tag(keeper::TAG_KEY),
        title: tag(keeper::TAG_TITLE),
        origin,
        project: a.project.clone(),
        argv: a.argv.clone(),
        cwd: a.cwd.clone().unwrap_or_default(),
        tags,
        pid: if exited { None } else { a.child_pid },
        state: if exited { TermState::Exited } else { TermState::Running },
        exit_code: a.exit.as_ref().and_then(|e| e.code),
        signal: a.exit.as_ref().and_then(|e| e.signal),
        size: size.unwrap_or(DEFAULT_SIZE),
        created_ms: created,
        finished_ms: exited.then(|| ended.unwrap_or(now)),
        last_activity_ms: now,
        adopted,
        session: tag(keeper::TAG_SESSION),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that ends before its keeper answers the create is still the newest finished
    /// session: its end is not cut to the keeper's whole second.
    #[test]
    fn fr_p9_a_session_ended_at_its_create_is_newer_than_one_ended_before_it() {
        let announce: Announce = serde_json::from_value(serde_json::json!({
            "term_id": "t_1",
            "control": "tcp://127.0.0.1:1",
            "state": "exited",
            "started_at": "2026-12-26T12:00:00Z",
            "exit": { "code": 0, "at": "2026-12-26T12:00:00Z" },
        }))
        .unwrap();
        let earlier_end = now_ms();
        assert!(record_of(&announce, false).finished_ms.unwrap() >= earlier_end);
        // One found by the listing ended at some time before: the keeper's word is all there is.
        assert_eq!(record_of(&announce, true).finished_ms, keeper::parse_utc_ms("2026-12-26T12:00:00Z"));
    }
}
