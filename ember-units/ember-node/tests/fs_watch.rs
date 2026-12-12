//! FR-W4d (#460) and FR-X9j: file watching as `FsWatch` work on a real node over the in-memory
//! transport.
//!
//! File system event timing varies by platform (FSEvents batches, inotify does not), so every
//! assertion waits for a condition with a generous bound and never sleeps and then asserts.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerGate, Transport};
use ember_network::work::client::{FsWatchStream, WorkClient, WorkError};
use ember_network::work::{
    compression, fs_watch_event, input, output, work, write_frame, Cancel, FrameReader, FrameWriter, FsChange,
    FsChangeKind, FsWatch, Input, Output, RefusalCode, Work, SERVICE,
};
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::fs_watch::WatchLimits;
use ember_node::work as node_work;

const TOKEN: &str = "node-token";
/// How long a condition may take to show up.
const BOUND: Duration = Duration::from_secs(20);

/// Serialize FSEvents/inotify integration tests so concurrent stream starts do not stall macOS
/// `fseventsd` under heavy load (#976).
static WATCH_SERIAL: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

struct Fx {
    root: PathBuf,
    outside: PathBuf,
    denied: PathBuf,
    client: WorkClient,
    server_t: Transport,
    node_t: Transport,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

async fn fx_with(limits: WatchLimits) -> Fx {
    let serial = WATCH_SERIAL.get_or_init(|| tokio::sync::Mutex::new(())).lock().await;
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().canonicalize().unwrap();
    let root = tmp.join("root");
    let outside = tmp.join("outside");
    let denied = root.join(".ember");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&denied).unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()]).with_denied(vec![denied.clone()]))
        .unwrap()
        .with_watch_limits(limits);
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(node_work::serve(&node_t, node, gate).unwrap());
    let client = WorkClient::new(Dialer::new(server_t.clone()), node_t.peer_id());
    Fx { root, outside, denied, client, server_t, node_t, _net: net, _dir: dir, _serial: serial }
}

async fn fx() -> Fx {
    fx_with(WatchLimits::default()).await
}

fn s(path: &Path) -> String {
    path.display().to_string()
}

async fn watch(f: &Fx, path: &Path, recursive: bool) -> Result<FsWatchStream, WorkError> {
    tokio::time::timeout(BOUND, f.client.fs_watch(FsWatch { path: s(path), recursive })).await.expect("timed out")
}

/// The next changes, `Some(None)` for an overflow, `None` when nothing came within `within`.
async fn next(w: &mut FsWatchStream, within: Duration) -> Option<Option<Vec<FsChange>>> {
    match tokio::time::timeout(within, w.next()).await {
        Ok(Ok(Some(fs_watch_event::Kind::Changes(c)))) => Some(Some(c.events)),
        Ok(Ok(Some(fs_watch_event::Kind::Overflow(_)))) => Some(None),
        Ok(Ok(Some(other))) => panic!("unexpected watch event {other:?}"),
        Ok(Ok(None)) | Ok(Err(_)) | Err(_) => None,
    }
}

/// Reads batches until `want` holds for one change (and returns its batch), or panics after
/// [`BOUND`].
async fn until(w: &mut FsWatchStream, what: &str, want: impl Fn(&FsChange) -> bool) -> Vec<FsChange> {
    let deadline = tokio::time::Instant::now() + BOUND;
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match next(w, left).await {
            Some(Some(events)) if events.iter().any(&want) => return events,
            Some(Some(events)) => seen.extend(events),
            Some(None) => seen.push(FsChange::default()),
            None => panic!("no change with {what} within {BOUND:?} (seen {seen:?})"),
        }
    }
}

fn is(c: &FsChange, kind: FsChangeKind, path: &Path) -> bool {
    c.kind() == kind && c.path == s(path)
}

/// Every event path read within `within`.
async fn paths_seen(w: &mut FsWatchStream, within: Duration) -> Vec<String> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return out;
        }
        match next(w, left).await {
            Some(Some(events)) => {
                for e in events {
                    out.push(e.path);
                    out.extend(e.to);
                }
            }
            Some(None) => continue,
            None => return out,
        }
    }
}

fn code(r: Result<FsWatchStream, WorkError>) -> RefusalCode {
    match r {
        Err(e) => e.code().unwrap_or_else(|| panic!("not a refusal: {e}")),
        Ok(w) => panic!("watching {}", w.root()),
    }
}

#[tokio::test]
async fn fr_x9j_a_watch_reports_a_created_file() {
    let f = fx().await;
    let mut w = watch(&f, &f.root, true).await.unwrap();
    assert_eq!(w.root(), s(&f.root));
    let a = f.root.join("a.txt");
    std::fs::write(&a, "one").unwrap();
    until(&mut w, "created a.txt", |c| is(c, FsChangeKind::Created, &a) || is(c, FsChangeKind::Changed, &a)).await;
}

#[tokio::test]
async fn fr_w4d_watch_reports_create_modify_rename_and_remove() {
    let f = fx().await;
    let mut w = watch(&f, &f.root, true).await.unwrap();
    let a = f.root.join("a.txt");
    std::fs::write(&a, "one").unwrap();
    until(&mut w, "created a.txt", |c| is(c, FsChangeKind::Created, &a) || is(c, FsChangeKind::Changed, &a)).await;

    std::fs::write(&a, "two, longer").unwrap();
    until(&mut w, "changed a.txt", |c| is(c, FsChangeKind::Changed, &a) || is(c, FsChangeKind::Created, &a)).await;

    let b = f.root.join("b.txt");
    std::fs::rename(&a, &b).unwrap();
    // A paired rename is one `renamed`; FSEvents reports it per path.
    until(&mut w, "the rename", |c| {
        (is(c, FsChangeKind::Renamed, &a) && c.to.as_deref() == Some(s(&b).as_str())) || is(c, FsChangeKind::Created, &b)
    })
    .await;

    std::fs::remove_file(&b).unwrap();
    until(&mut w, "removed b.txt", |c| is(c, FsChangeKind::Removed, &b)).await;
}

#[tokio::test]
async fn fr_w4d_repeated_writes_are_coalesced_into_one_entry_per_path() {
    let f = fx().await;
    let mut w = watch(&f, &f.root, true).await.unwrap();
    let a = f.root.join("many.txt");
    for i in 0..50 {
        std::fs::write(&a, format!("{i}")).unwrap();
    }
    let events = until(&mut w, "a change of many.txt", |c| c.path == s(&a)).await;
    assert_eq!(events.iter().filter(|c| c.path == s(&a)).count(), 1, "one batch lists a path once: {events:?}");
}

#[tokio::test]
async fn fr_w4d_paths_outside_the_roots_or_denied_are_refused() {
    let f = fx().await;
    assert_eq!(code(watch(&f, &f.outside, true).await), RefusalCode::ForbiddenPath);
    assert_eq!(code(watch(&f, &f.denied, true).await), RefusalCode::ForbiddenPath);
    assert_eq!(code(watch(&f, &f.root.join("nope"), true).await), RefusalCode::NotFound);
    assert_eq!(code(watch(&f, Path::new("relative/path"), true).await), RefusalCode::BadRequest);
}

#[tokio::test]
async fn fr_w4d_a_denied_file_inside_a_watched_tree_gives_no_event() {
    let f = fx().await;
    let mut w = watch(&f, &f.root, true).await.unwrap();
    std::fs::write(f.denied.join("server-token"), "secret").unwrap();
    // A file outside the denied entry, written after, proves events flow.
    let marker = f.root.join("marker.txt");
    std::fs::write(&marker, "x").unwrap();
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + BOUND;
    while !seen.iter().any(|p: &String| *p == s(&marker)) {
        assert!(tokio::time::Instant::now() < deadline, "no event for the marker: {seen:?}");
        seen.extend(paths_seen(&mut w, Duration::from_millis(500)).await);
    }
    seen.extend(paths_seen(&mut w, Duration::from_secs(1)).await);
    let den = s(&f.denied);
    assert!(!seen.iter().any(|p| p.starts_with(&den)), "a denied path leaked: {seen:?}");
}

#[tokio::test]
async fn fr_x9j_cancel_ends_the_watch_stream() {
    let f = fx().await;
    let conn = f.server_t.connect(f.node_t.peer_id(), SERVICE).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap().into_split();
    let kind = work::Kind::FsWatch(FsWatch { path: s(&f.root), recursive: true });
    let first = Work { kind: Some(kind.clone()), ..Default::default() };
    write_frame(&mut send, &first).await.unwrap();
    let c = compression(&first, &kind).unwrap();
    let (mut writer, mut reader) = (FrameWriter::new(c).unwrap(), FrameReader::new(c).unwrap());
    let started = tokio::time::timeout(BOUND, reader.read::<_, Output>(&mut recv)).await.unwrap().unwrap();
    assert!(
        matches!(started, Some(Output { kind: Some(output::Kind::FsWatchEvent(_)) })),
        "the watch started: {started:?}"
    );
    writer.write(&mut send, &Input { kind: Some(input::Kind::Cancel(Cancel {})) }).await.unwrap();
    tokio::io::AsyncWriteExt::flush(&mut send).await.unwrap();
    // A file written now must not keep the stream alive: the node ends it.
    std::fs::write(f.root.join("after.txt"), "x").unwrap();
    let end = tokio::time::timeout(BOUND, reader.read::<_, Output>(&mut recv)).await.expect("the stream did not end");
    assert!(matches!(end, Ok(None)), "the node finished the stream after Cancel: {end:?}");
}

#[tokio::test]
async fn fr_w4d_the_node_cap_answers_and_a_cancelled_watch_gives_its_place_back() {
    let f = fx_with(WatchLimits { total: 1, ..WatchLimits::default() }).await;
    let one = watch(&f, &f.root, true).await.unwrap();
    assert_eq!(code(watch(&f, &f.root, false).await), RefusalCode::Conflict, "per node");
    tokio::time::timeout(BOUND, one.cancel()).await.unwrap().unwrap();
    let deadline = tokio::time::Instant::now() + BOUND;
    loop {
        match watch(&f, &f.root, true).await {
            Ok(_) => break,
            Err(e) => assert!(tokio::time::Instant::now() < deadline, "the cancelled watch kept its place: {e}"),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Dropping a stream without Cancel gives the place back too.
    drop(watch(&f, &f.root, true).await);
    let deadline = tokio::time::Instant::now() + BOUND;
    loop {
        match watch(&f, &f.root, true).await {
            Ok(_) => break,
            Err(e) => assert!(tokio::time::Instant::now() < deadline, "the dropped watch kept its place: {e}"),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn fr_w4d_a_batch_over_the_cap_is_signalled_as_overflow() {
    let f = fx_with(WatchLimits { batch_events: 5, ..WatchLimits::default() }).await;
    let mut w = watch(&f, &f.root, true).await.unwrap();
    for i in 0..40 {
        std::fs::write(f.root.join(format!("f{i}.txt")), "x").unwrap();
    }
    let deadline = tokio::time::Instant::now() + BOUND;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match next(&mut w, left).await {
            Some(None) => break,
            Some(Some(_)) => continue,
            None => panic!("no overflow within {BOUND:?}"),
        }
    }
}

#[tokio::test]
async fn fr_w4d_git_internals_are_dropped_except_what_scm_needs() {
    let f = fx().await;
    let git = f.root.join(".git");
    std::fs::create_dir_all(git.join("objects/ab")).unwrap();
    std::fs::create_dir_all(git.join("refs/heads")).unwrap();
    let mut w = watch(&f, &f.root, true).await.unwrap();
    std::fs::write(git.join("objects/ab/cdef"), "blob").unwrap();
    std::fs::write(git.join("index.lock"), "lock").unwrap();
    std::fs::write(git.join("refs/heads/main"), "0000").unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let mut seen = Vec::new();
    let (head, main) = (s(&git.join("HEAD")), s(&git.join("refs/heads/main")));
    let deadline = tokio::time::Instant::now() + BOUND;
    while !(seen.contains(&head) && seen.contains(&main)) {
        assert!(tokio::time::Instant::now() < deadline, "HEAD and the ref were not reported: {seen:?}");
        seen.extend(paths_seen(&mut w, Duration::from_millis(500)).await);
    }
    seen.extend(paths_seen(&mut w, Duration::from_secs(1)).await);
    assert!(!seen.iter().any(|p| p.contains("/objects")), "objects leaked: {seen:?}");
    assert!(!seen.iter().any(|p| p.ends_with("index.lock")), "the lock file leaked: {seen:?}");
}
