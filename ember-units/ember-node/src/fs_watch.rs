//! File watching (SPEC `FR-W4d`, #460), carried out as the `FsWatch` work kind (`crate::work`,
//! SPEC `FR-X9j`): one [`Watching`] per work stream, one watched path each.
//!
//! The server relays the changes to its clients (the 파일 tree, VCS status, external-change
//! prompts). The editor does not use it: the OSE on each node watches its own files
//! (`INTENT.md` D42).
//!
//! Every watched path passes [`PathPolicy::resolve_existing`]; events for a path outside the
//! roots or in a denied entry are dropped, and so are `.git` internals other than what SCM needs
//! ([`git_ignored`]). Events are collected for [`WatchLimits::debounce`] from the first one and
//! merged per path ([`merge`]).
//!
//! One native watcher per watch (a polling watcher when the watched folder is on a network
//! share, `ember_platform::fs_kind`).

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ember_platform::fs_kind::{fs_kind, FsKind};
use notify::event::{ModifyKind, RenameMode};
use notify::{Config, Event, EventKind, PollWatcher, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::api::Node;
use crate::policy::{PathPolicy, PolicyError};

/// Bounds of the watches. The defaults are the SPEC's. (The per-socket bound of the server's
/// relay is the relay's.)
#[derive(Debug, Clone, Copy)]
pub struct WatchLimits {
    /// Watches this node may hold at once.
    pub total: usize,
    /// Events one batch of one watch may carry; more is `overflow`.
    pub batch_events: usize,
    /// How long events are collected from the first one before they are sent.
    pub debounce: Duration,
    /// Raw OS events queued between the watcher thread and the watch; a full queue is
    /// `overflow`.
    pub queue: usize,
    /// Interval of the polling watcher used on network shares.
    pub poll_interval: Duration,
}

impl Default for WatchLimits {
    fn default() -> Self {
        Self {
            total: 1024,
            batch_events: 1000,
            debounce: Duration::from_millis(100),
            queue: 4096,
            poll_interval: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Created,
    Changed,
    Removed,
    Renamed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEvent {
    pub kind: ChangeKind,
    pub path: PathBuf,
    /// The new path of a rename.
    pub to: Option<PathBuf>,
}

/// The files inside a `.git` directory that still produce events: what `git status` and the
/// branch display read. Everything under `refs/` is kept too.
pub const GIT_KEPT: [&str; 4] = ["HEAD", "index", "packed-refs", "MERGE_HEAD"];

/// Whether `path` is a `.git` internal that is dropped. A path with no `.git` component, the
/// `.git` entry itself, [`GIT_KEPT`] files directly in it and anything below `.git/refs` are kept.
pub fn git_ignored(path: &Path) -> bool {
    let parts: Vec<&std::ffi::OsStr> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s),
            _ => None,
        })
        .collect();
    let Some(at) = parts.iter().rposition(|p| *p == ".git") else { return false };
    let rest = &parts[at + 1..];
    match rest {
        [] => false,
        [first, ..] if *first == "refs" => false,
        [only] => !GIT_KEPT.iter().any(|k| *only == *k),
        _ => true,
    }
}

/// One path's pending change merged with a newer one: created then changed stays created,
/// removed then created is changed (the file is there again, with new content), otherwise the
/// newer kind wins.
pub fn merge(old: ChangeKind, new: ChangeKind) -> ChangeKind {
    match (old, new) {
        (ChangeKind::Created, ChangeKind::Changed) => ChangeKind::Created,
        (ChangeKind::Removed, ChangeKind::Created) => ChangeKind::Changed,
        (_, new) => new,
    }
}

/// The events of one watch collected for one batch, in first-seen order, one entry per path.
#[derive(Debug, Default)]
pub struct Batch {
    order: Vec<WatchEvent>,
    index: HashMap<PathBuf, usize>,
}

impl Batch {
    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Add a created, changed or removed event of `path`, merged with a pending one.
    pub fn push(&mut self, kind: ChangeKind, path: PathBuf) {
        if let Some(&i) = self.index.get(&path) {
            let e = &mut self.order[i];
            if e.kind != ChangeKind::Renamed {
                e.kind = merge(e.kind, kind);
                return;
            }
        }
        self.index.insert(path.clone(), self.order.len());
        self.order.push(WatchEvent { kind, path, to: None });
    }

    /// Add a paired rename. A pending `removed` of `from` and `created` of `to` (the halves some
    /// platforms report before the pair) are folded into it.
    pub fn rename(&mut self, from: PathBuf, to: PathBuf) {
        let half = |b: &Batch, p: &Path, k: ChangeKind| b.index.get(p).is_some_and(|&i| b.order[i].kind == k);
        let drop_from = half(self, &from, ChangeKind::Removed);
        let drop_to = half(self, &to, ChangeKind::Created);
        if drop_from || drop_to {
            self.order.retain(|e| {
                !((drop_from && e.path == from && e.kind == ChangeKind::Removed)
                    || (drop_to && e.path == to && e.kind == ChangeKind::Created))
            });
            self.reindex();
        }
        self.order.push(WatchEvent { kind: ChangeKind::Renamed, path: from, to: Some(to) });
    }

    fn reindex(&mut self) {
        self.index = self.order.iter().enumerate().filter(|(_, e)| e.kind != ChangeKind::Renamed).map(|(i, e)| (e.path.clone(), i)).collect();
    }

    pub fn take(&mut self) -> Vec<WatchEvent> {
        self.index.clear();
        std::mem::take(&mut self.order)
    }
}

/// One OS change, already mapped from a `notify` event.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Raw {
    One(ChangeKind, PathBuf),
    Rename(PathBuf, PathBuf),
}

/// Map a `notify` event. Access events are dropped. A rename the platform reports per path
/// (FSEvents: `Modify(Name(Any))`) is `created` when the path exists and `removed` when not.
fn map_event(ev: &Event) -> Vec<Raw> {
    let each = |k: ChangeKind| ev.paths.iter().map(|p| Raw::One(k, p.clone())).collect();
    match &ev.kind {
        EventKind::Access(_) => Vec::new(),
        EventKind::Create(_) => each(ChangeKind::Created),
        EventKind::Remove(_) => each(ChangeKind::Removed),
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) if ev.paths.len() == 2 => {
            vec![Raw::Rename(ev.paths[0].clone(), ev.paths[1].clone())]
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => each(ChangeKind::Removed),
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => each(ChangeKind::Created),
        EventKind::Modify(ModifyKind::Name(_)) => ev
            .paths
            .iter()
            .map(|p| {
                let k = if std::fs::symlink_metadata(p).is_ok() { ChangeKind::Created } else { ChangeKind::Removed };
                Raw::One(k, p.clone())
            })
            .collect(),
        _ => each(ChangeKind::Changed),
    }
}

/// Whether an event path may be reported: inside a root, not denied, not a dropped `.git`
/// internal. Event paths are not canonicalized (a removed file has none); they are spelled below
/// the canonical watched path, and the watcher does not follow symlinks.
fn reportable(policy: &PathPolicy, path: &Path) -> bool {
    policy.roots().iter().any(|r| path.starts_with(r)) && !policy.is_denied(path) && !git_ignored(path)
}

struct WatchEntry {
    root: PathBuf,
    recursive: bool,
    poll: bool,
}

impl WatchEntry {
    fn covers(&self, path: &Path) -> bool {
        path == self.root || (if self.recursive { path.starts_with(&self.root) } else { path.parent() == Some(&self.root) })
    }
}

/// OS registrations of one watch.
#[derive(Default)]
struct Registrations {
    native: Option<RecommendedWatcher>,
    poll: Option<PollWatcher>,
    /// (poll, path) -> (registered recursively, watches using it)
    paths: HashMap<(bool, PathBuf), (bool, usize)>,
}

type RawTx = mpsc::Sender<notify::Result<Event>>;

impl Registrations {
    fn handler(tx: &RawTx, overflow: &Arc<AtomicBool>) -> impl FnMut(notify::Result<Event>) + Send + 'static {
        let (tx, overflow) = (tx.clone(), overflow.clone());
        move |res| {
            if tx.try_send(res).is_err() {
                overflow.store(true, Ordering::SeqCst);
            }
        }
    }

    fn add(&mut self, e: &WatchEntry, tx: &RawTx, overflow: &Arc<AtomicBool>, limits: &WatchLimits) -> notify::Result<()> {
        let key = (e.poll, e.root.clone());
        let (registered_recursive, users) = self.paths.get(&key).copied().unwrap_or((false, 0));
        let need = users == 0 || (e.recursive && !registered_recursive);
        if need {
            let mode = if e.recursive || registered_recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
            let config = Config::default().with_follow_symlinks(false);
            if e.poll {
                if self.poll.is_none() {
                    self.poll = Some(PollWatcher::new(Self::handler(tx, overflow), config.with_poll_interval(limits.poll_interval))?);
                }
                let w = self.poll.as_mut().expect("just set");
                if users > 0 {
                    let _ = w.unwatch(&e.root);
                }
                w.watch(&e.root, mode)?;
            } else {
                if self.native.is_none() {
                    self.native = Some(RecommendedWatcher::new(Self::handler(tx, overflow), config)?);
                }
                let w = self.native.as_mut().expect("just set");
                if users > 0 {
                    let _ = w.unwatch(&e.root);
                }
                w.watch(&e.root, mode)?;
            }
        }
        self.paths.insert(key, (registered_recursive || e.recursive, users + 1));
        Ok(())
    }

    fn remove(&mut self, e: &WatchEntry) {
        let key = (e.poll, e.root.clone());
        let Some((rec, users)) = self.paths.get(&key).copied() else { return };
        if users > 1 {
            self.paths.insert(key, (rec, users - 1));
            return;
        }
        self.paths.remove(&key);
        let _ = if e.poll {
            self.poll.as_mut().map(|w| w.unwatch(&e.root))
        } else {
            self.native.as_mut().map(|w| w.unwatch(&e.root))
        };
    }
}

/// Gives the node-wide watch count back when a watch ends.
struct TotalGuard {
    total: Arc<AtomicUsize>,
    held: usize,
}

impl TotalGuard {
    fn take(&mut self, cap: usize) -> bool {
        let ok = self
            .total
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < cap).then_some(n + 1))
            .is_ok();
        if ok {
            self.held += 1;
        }
        ok
    }

    fn give(&mut self) {
        if self.held > 0 {
            self.held -= 1;
            self.total.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for TotalGuard {
    fn drop(&mut self) {
        self.total.fetch_sub(self.held, Ordering::SeqCst);
    }
}

/// Why a watch was not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchRefusal {
    BadRequest,
    ForbiddenPath,
    NotFound,
    /// The node holds [`WatchLimits::total`] watches.
    TooManyWatches,
    /// The OS watcher could not watch the path.
    WatchFailed,
}

/// What a running watch reports next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// The changes collected over one debounce window.
    Changes(Vec<WatchEvent>),
    /// Events were lost: read the tree again.
    Overflow,
}

/// The id of the one watch a [`Watching`] holds in the tables [`absorb`] shares.
const ID: u64 = 0;

/// One watched path. Dropping it stops the OS watcher and gives its place under the node's cap
/// back.
pub struct Watching {
    root: PathBuf,
    limits: WatchLimits,
    policy: PathPolicy,
    // Dropped before `total`, so the OS watcher stops first.
    regs: Registrations,
    // Kept so the queue never closes while the watch lives.
    _tx: RawTx,
    rx: mpsc::Receiver<notify::Result<Event>>,
    queue_full: Arc<AtomicBool>,
    watches: HashMap<u64, WatchEntry>,
    pending: HashMap<u64, Batch>,
    overflowed: HashSet<u64>,
    deadline: Option<tokio::time::Instant>,
    _total: TotalGuard,
}

impl Watching {
    /// Starts watching `path` (recursively or its direct children only) under `node`'s policy
    /// and caps.
    pub fn open(node: &Node, path: &Path, recursive: bool) -> Result<Watching, (WatchRefusal, String)> {
        let limits = *node.watch_limits();
        let policy = node.policy().clone();
        let root = policy.resolve_existing(path).map_err(|e| {
            let refusal = match &e {
                PolicyError::NotAbsolute(_) => WatchRefusal::BadRequest,
                PolicyError::Outside(_) => WatchRefusal::ForbiddenPath,
                PolicyError::Io(_, io) if io.kind() == std::io::ErrorKind::NotFound => WatchRefusal::NotFound,
                PolicyError::Io(..) => WatchRefusal::BadRequest,
            };
            (refusal, e.to_string())
        })?;
        let mut total = TotalGuard { total: node.watch_total().clone(), held: 0 };
        if !total.take(limits.total) {
            return Err((WatchRefusal::TooManyWatches, format!("at most {} watches on this computer", limits.total)));
        }
        let (tx, rx) = mpsc::channel::<notify::Result<Event>>(limits.queue.max(1));
        let queue_full = Arc::new(AtomicBool::new(false));
        let poll = fs_kind(&root) == FsKind::Network;
        let entry = WatchEntry { root: root.clone(), recursive, poll };
        let mut regs = Registrations::default();
        regs.add(&entry, &tx, &queue_full, &limits).map_err(|e| (WatchRefusal::WatchFailed, e.to_string()))?;
        Ok(Watching {
            root,
            limits,
            policy,
            regs,
            _tx: tx,
            rx,
            queue_full,
            watches: HashMap::from([(ID, entry)]),
            pending: HashMap::new(),
            overflowed: HashSet::new(),
            deadline: None,
            _total: total,
        })
    }

    /// The canonical path watched; event paths are below it.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Waits for the next batch of changes, or an overflow. Cancel safe: the events collected so
    /// far stay with the watch.
    pub async fn next(&mut self) -> Next {
        loop {
            let flush_at = self.deadline;
            tokio::select! {
                Some(res) = self.rx.recv() => {
                    absorb(res, &self.policy, &self.watches, &mut self.pending, &mut self.overflowed, self.limits.batch_events);
                    if self.deadline.is_none() && (!self.pending.is_empty() || !self.overflowed.is_empty()) {
                        self.deadline = Some(tokio::time::Instant::now() + self.limits.debounce);
                    }
                }
                _ = async { tokio::time::sleep_until(flush_at.expect("guarded")).await }, if flush_at.is_some() => {
                    self.deadline = None;
                    if self.queue_full.swap(false, Ordering::SeqCst) {
                        self.overflowed.insert(ID);
                    }
                    if self.overflowed.remove(&ID) {
                        self.pending.clear();
                        return Next::Overflow;
                    }
                    if let Some(mut batch) = self.pending.remove(&ID) {
                        if !batch.is_empty() {
                            return Next::Changes(batch.take());
                        }
                    }
                }
            }
            // A full queue with no event behind it still needs a flush.
            if self.deadline.is_none() && self.queue_full.load(Ordering::SeqCst) {
                self.deadline = Some(tokio::time::Instant::now() + self.limits.debounce);
            }
        }
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        // Unregister before the queue and the cap go.
        if let Some(entry) = self.watches.get(&ID) {
            self.regs.remove(entry);
        }
    }
}

fn absorb(
    res: notify::Result<Event>,
    policy: &PathPolicy,
    watches: &HashMap<u64, WatchEntry>,
    pending: &mut HashMap<u64, Batch>,
    overflowed: &mut HashSet<u64>,
    cap: usize,
) {
    let affected = |paths: &[PathBuf]| -> Vec<u64> {
        if paths.is_empty() {
            watches.keys().copied().collect()
        } else {
            watches.iter().filter(|(_, w)| paths.iter().any(|p| p.starts_with(&w.root) || w.root.starts_with(p))).map(|(id, _)| *id).collect()
        }
    };
    let ev = match res {
        Ok(ev) => ev,
        Err(e) => {
            overflowed.extend(affected(&e.paths));
            return;
        }
    };
    if ev.need_rescan() {
        overflowed.extend(affected(&ev.paths));
        return;
    }
    for raw in map_event(&ev) {
        for (id, w) in watches {
            if overflowed.contains(id) {
                continue;
            }
            let batch = pending.entry(*id).or_default();
            match &raw {
                Raw::One(kind, p) => {
                    if w.covers(p) && reportable(policy, p) {
                        batch.push(*kind, p.clone());
                    }
                }
                Raw::Rename(from, to) => {
                    let f = w.covers(from) && reportable(policy, from);
                    let t = w.covers(to) && reportable(policy, to);
                    match (f, t) {
                        (true, true) => batch.rename(from.clone(), to.clone()),
                        (true, false) => batch.push(ChangeKind::Removed, from.clone()),
                        (false, true) => batch.push(ChangeKind::Created, to.clone()),
                        (false, false) => {}
                    }
                }
            }
            if batch.len() > cap {
                pending.remove(id);
                overflowed.insert(*id);
            }
        }
    }
    pending.retain(|_, b| !b.is_empty());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_w4d_git_ignore_keeps_what_scm_needs() {
        for kept in [
            "/r/src/main.rs",
            "/r/.git",
            "/r/.git/HEAD",
            "/r/.git/index",
            "/r/.git/packed-refs",
            "/r/.git/MERGE_HEAD",
            "/r/.git/refs/heads/main",
            "/r/.git/refs/remotes/origin/feat/x",
            "/r/.gitignore",
            "/r/.github/workflows/test.yml",
        ] {
            assert!(!git_ignored(Path::new(kept)), "{kept} must be kept");
        }
    }

    #[test]
    fn fr_w4d_git_ignore_drops_objects_logs_and_locks() {
        for dropped in [
            "/r/.git/objects/ab/cdef",
            "/r/.git/objects/pack/pack-1.pack",
            "/r/.git/logs/HEAD",
            "/r/.git/index.lock",
            "/r/.git/HEAD.lock",
            "/r/.git/FETCH_HEAD",
            "/r/.git/config",
            "/r/.git/hooks/pre-commit",
            "/r/.git/modules/sub/HEAD",
            "/r/vendor/dep/.git/objects/x",
        ] {
            assert!(git_ignored(Path::new(dropped)), "{dropped} must be dropped");
        }
    }

    #[test]
    fn fr_w4d_merge_rules() {
        use ChangeKind::*;
        assert_eq!(merge(Created, Changed), Created);
        assert_eq!(merge(Removed, Created), Changed);
        assert_eq!(merge(Changed, Changed), Changed);
        assert_eq!(merge(Created, Removed), Removed);
        assert_eq!(merge(Changed, Removed), Removed);
    }

    #[test]
    fn fr_w4d_merge_batch_lists_a_path_once_and_folds_rename_halves() {
        let mut b = Batch::default();
        b.push(ChangeKind::Created, "/r/a".into());
        b.push(ChangeKind::Changed, "/r/a".into());
        b.push(ChangeKind::Changed, "/r/a".into());
        b.push(ChangeKind::Removed, "/r/x".into());
        b.push(ChangeKind::Created, "/r/y".into());
        b.rename("/r/x".into(), "/r/y".into());
        let out = b.take();
        assert_eq!(
            out,
            vec![
                WatchEvent { kind: ChangeKind::Created, path: "/r/a".into(), to: None },
                WatchEvent { kind: ChangeKind::Renamed, path: "/r/x".into(), to: Some("/r/y".into()) },
            ]
        );
        assert!(b.is_empty());
    }

    #[test]
    fn fr_w4d_a_non_recursive_watch_covers_direct_children_only() {
        let w = WatchEntry { root: "/r".into(), recursive: false, poll: false };
        assert!(w.covers(Path::new("/r")));
        assert!(w.covers(Path::new("/r/a")));
        assert!(!w.covers(Path::new("/r/a/b")));
        let w = WatchEntry { root: "/r".into(), recursive: true, poll: false };
        assert!(w.covers(Path::new("/r/a/b")));
        assert!(!w.covers(Path::new("/rx/a")));
    }
}
