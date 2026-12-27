//! File work on the node (SPEC `FR-X9j`): every `Fs*` kind against a real node over the in-memory
//! transport, through the server's work client (`ember_network::work::client`) and, where the
//! frames themselves are the point, through a raw work stream.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Connection, Dialer, RecvHalf, SendHalf, Transport};
use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::*;
use ember_network::Network;
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::work as node_work;
use ember_platform::fs::sha256_bytes;

struct Fixture {
    client: WorkClient,
    root: PathBuf,
    /// A directory beside the root, outside every allowed root.
    outside: PathBuf,
    server_t: Transport,
    node_t: Network,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn path(&self, rel: &str) -> String {
        self.root.join(rel).display().to_string()
    }
}

async fn start() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (root, outside) = (base.join("root"), base.join("outside"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
    let node = Node::new(NodeConfig::new("test-token", vec![root.clone()])).unwrap();
    let net = MemNetwork::new();
    let (node_t, server_t) = (Network::in_memory(&net), net.transport());
    node_t.gate().allow(server_t.peer_id());
    tokio::spawn(node_work::serve(&node_t, node).unwrap());
    let client = WorkClient::new(Dialer::new(server_t.clone()), node_t.peer_id());
    Fixture { client, root, outside, server_t, node_t, _net: net, _dir: dir }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future).await.expect("timed out")
}

/// The refusal `result` ended with: its code and errno.
fn refusal<T: std::fmt::Debug>(result: Result<T, WorkError>) -> (RefusalCode, String) {
    match result {
        Err(error @ WorkError::Refused { .. }) => (error.code().unwrap(), error.errno().unwrap_or_default().to_string()),
        other => panic!("not a refusal: {other:?}"),
    }
}

fn read_req(path: String, offset: u64, len: Option<u64>, hash: bool) -> FsRead {
    FsRead { path, offset, len, hash }
}

/// Bytes that do not repeat within a chunk, so a chunk out of place shows.
fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 + i / 251) as u8).collect()
}

// ---------------------------------------------------------------------------------------------
// A raw work stream, for the frames themselves.

struct Stream {
    _conn: Connection,
    send: SendHalf,
    recv: RecvHalf,
    writer: FrameWriter,
    reader: FrameReader,
}

async fn open(f: &Fixture, work: Work) -> Stream {
    within(async {
        let conn = f.server_t.connect(f.node_t.peer_id(), SERVICE).await.unwrap();
        let (mut send, recv) = conn.open_bi().await.unwrap().into_split();
        write_frame(&mut send, &work).await.unwrap();
        let kind = work.kind.clone().unwrap();
        let compression = compression(&work, &kind).unwrap();
        Stream { _conn: conn, send, recv, writer: FrameWriter::new(compression).unwrap(), reader: FrameReader::new(compression).unwrap() }
    })
    .await
}

impl Stream {
    async fn next(&mut self) -> Option<output::Kind> {
        within(self.reader.read::<_, Output>(&mut self.recv)).await.unwrap().map(|o| o.kind.expect("an output kind"))
    }

    async fn chunk(&mut self, offset: u64, data: &[u8]) {
        let input = Input { kind: Some(input::Kind::FileChunk(FileChunk { offset, data: data.to_vec() })) };
        within(self.writer.write(&mut self.send, &input)).await.unwrap();
    }
}

fn zstd(kind: work::Kind) -> Work {
    Work { kind: Some(kind), encoding: Encoding::Zstd as i32, ..Default::default() }
}

fn refused_code(kind: Option<output::Kind>) -> RefusalCode {
    match kind {
        Some(output::Kind::Refused(refused)) => refused.code(),
        other => panic!("not a refusal: {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Criterion 2: each kind does what its HTTP route did.

#[tokio::test]
async fn fr_x9j_stat_lstat_and_readlink_of_a_file_and_a_symlink() {
    let f = start().await;
    std::fs::write(f.root.join("a.txt"), b"hello").unwrap();
    std::os::unix::fs::symlink("a.txt", f.root.join("link")).unwrap();

    let stat = within(f.client.fs_stat(f.path("a.txt"))).await.unwrap();
    assert_eq!((stat.kind(), stat.size, stat.path.as_str()), (FileKind::File, 5, f.path("a.txt").as_str()));
    assert!(stat.mtime_ms.is_some() && stat.ino.is_some());

    let followed = within(f.client.fs_stat(f.path("link"))).await.unwrap();
    assert_eq!((followed.kind(), followed.size), (FileKind::File, 5), "stat follows the link");
    let link = within(f.client.fs_lstat(f.path("link"))).await.unwrap();
    assert_eq!(link.kind(), FileKind::Symlink, "lstat does not");

    let target = within(f.client.fs_readlink(f.path("link"))).await.unwrap();
    assert_eq!(target.target, "a.txt", "the target as stored");
}

#[tokio::test]
async fn fr_x9j_list_is_sorted_by_name() {
    let f = start().await;
    for name in ["b.rs", "a.rs", "c"] {
        std::fs::write(f.root.join(name), name).unwrap();
    }
    std::fs::create_dir(f.root.join("d")).unwrap();
    let listing = within(f.client.fs_list(f.path(""))).await.unwrap();
    let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["a.rs", "b.rs", "c", "d"]);
    assert_eq!(listing.entries[3].kind(), FileKind::Dir);
    assert_eq!(listing.entries[0].size, 4);
}

#[tokio::test]
async fn fr_x9j_read_by_offset_and_length_with_and_without_the_hash() {
    let f = start().await;
    std::fs::write(f.root.join("a.txt"), b"hello world").unwrap();

    let read = within(f.client.fs_read(read_req(f.path("a.txt"), 6, Some(3), true))).await.unwrap();
    assert_eq!(read.data, b"wor");
    assert_eq!((read.head.size, read.head.offset, read.head.len, read.head.eof), (11, 6, 3, false));
    assert_eq!(read.head.sha256.as_deref(), Some(sha256_bytes(b"hello world").as_str()), "the whole file's hash");

    let rest = within(f.client.fs_read(read_req(f.path("a.txt"), 6, None, false))).await.unwrap();
    assert_eq!((rest.data.as_slice(), rest.head.eof, rest.head.sha256), (&b"world"[..], true, None));

    let past = within(f.client.fs_read(read_req(f.path("a.txt"), 50, Some(4), false))).await.unwrap();
    assert!(past.data.is_empty() && past.head.eof);
}

/// A read names the inode its bytes come from, as a stat does, so a reader of several ranges sees
/// that the file was replaced by one with the same size and time (#1547).
#[tokio::test]
async fn fr_x9j_a_read_names_the_inode_of_the_file_it_read() {
    let f = start().await;
    std::fs::write(f.root.join("a.txt"), b"hello").unwrap();
    let stat = within(f.client.fs_stat(f.path("a.txt"))).await.unwrap();
    let first = within(f.client.fs_read(read_req(f.path("a.txt"), 0, Some(2), false))).await.unwrap().head;
    assert_eq!((first.ino, first.size, first.mtime_ms), (stat.ino, stat.size, stat.mtime_ms));
    assert!(first.ino.is_some());

    std::fs::write(f.root.join("b.txt"), b"HELLO").unwrap();
    std::fs::rename(f.root.join("b.txt"), f.root.join("a.txt")).unwrap();
    let second = within(f.client.fs_read(read_req(f.path("a.txt"), 2, None, false))).await.unwrap().head;
    assert_eq!(second.size, first.size);
    assert_ne!(second.ino, first.ino);
}

#[tokio::test]
async fn fr_x9j_write_with_expect_absent_and_with_a_hash() {
    let f = start().await;
    let path = f.path("new/main.rs");
    let absent = FsWrite { path: path.clone(), expect: Some(fs_write::Expect::Absent(Empty {})), create_parents: true, ..Default::default() };
    let written = within(f.client.fs_write(absent.clone(), b"fn main() {}")).await.unwrap();
    assert_eq!((written.size, written.sha256.as_str()), (12, sha256_bytes(b"fn main() {}").as_str()));
    assert_eq!(std::fs::read(&path).unwrap(), b"fn main() {}");

    // The file exists now: create-only fails, with the current hash.
    let error = within(f.client.fs_write(absent, b"other")).await.unwrap_err();
    assert_eq!(error.code(), Some(RefusalCode::PreconditionFailed));
    assert_eq!(error.precondition_actual(), Some(Some(written.sha256.as_str())));

    let matching = FsWrite { path: path.clone(), expect: Some(fs_write::Expect::Sha256(written.sha256.clone())), ..Default::default() };
    within(f.client.fs_write(matching.clone(), b"fn main() { run() }")).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"fn main() { run() }");

    // The hash no longer matches: nothing changes.
    let error = within(f.client.fs_write(matching, b"stale")).await.unwrap_err();
    assert_eq!(error.code(), Some(RefusalCode::PreconditionFailed));
    assert_eq!(std::fs::read(&path).unwrap(), b"fn main() { run() }");

    // create_new is a create-only write of nothing.
    within(f.client.fs_create_new(f.path("empty"))).await.unwrap();
    assert_eq!(std::fs::read(f.root.join("empty")).unwrap(), b"");
    assert_eq!(within(f.client.fs_create_new(f.path("empty"))).await.unwrap_err().code(), Some(RefusalCode::PreconditionFailed));
}

#[tokio::test]
async fn fr_x9j_pwrite_writes_in_place_at_an_offset() {
    let f = start().await;
    std::fs::write(f.root.join("main.rs"), b"fn main() {}").unwrap();
    let stat = within(f.client.fs_pwrite(f.path("main.rs"), 3, b"MAIN")).await.unwrap();
    assert_eq!(stat.size, 12);
    assert_eq!(std::fs::read(f.root.join("main.rs")).unwrap(), b"fn MAIN() {}");
    let grown = within(f.client.fs_pwrite(f.path("main.rs"), 12, b"\n")).await.unwrap();
    assert_eq!(grown.size, 13);
}

#[tokio::test]
async fn fr_x9j_mkdir_remove_and_rename() {
    let f = start().await;
    let dir = within(f.client.fs_mkdir(FsMkdir { path: f.path("a/b/c"), parents: true, mode: Some(0o750) })).await.unwrap();
    assert_eq!(dir.kind(), FileKind::Dir);
    assert_eq!(dir.mode & 0o777, 0o750);
    let (code, errno) = refusal(within(f.client.fs_mkdir(FsMkdir { path: f.path("a"), ..Default::default() })).await);
    assert_eq!((code, errno.as_str()), (RefusalCode::Conflict, "EEXIST"));

    std::fs::write(f.root.join("a/b/c/f.txt"), b"x").unwrap();
    std::fs::write(f.root.join("other.txt"), b"y").unwrap();
    let (code, errno) = refusal(within(f.client.fs_remove(f.path("a"), false)).await);
    assert_eq!((code, errno.as_str()), (RefusalCode::Conflict, "ENOTEMPTY"));

    let keep = FsRename { from: f.path("other.txt"), to: f.path("a/b/c/f.txt"), overwrite: false };
    let (code, errno) = refusal(within(f.client.fs_rename(keep.clone())).await);
    assert_eq!((code, errno.as_str()), (RefusalCode::Conflict, "EEXIST"));
    within(f.client.fs_rename(FsRename { overwrite: true, ..keep })).await.unwrap();
    assert_eq!(std::fs::read(f.root.join("a/b/c/f.txt")).unwrap(), b"y");
    assert!(!f.root.join("other.txt").exists());

    within(f.client.fs_remove(f.path("a/b/c/f.txt"), false)).await.unwrap();
    within(f.client.fs_remove(f.path("a"), true)).await.unwrap();
    assert!(!f.root.join("a").exists());
}

#[tokio::test]
async fn fr_x9j_symlink_and_setattr() {
    let f = start().await;
    std::fs::write(f.root.join("cfg.toml"), b"x = 1").unwrap();
    let link = within(f.client.fs_symlink(f.path("cfg"), "cfg.toml")).await.unwrap();
    assert_eq!(link.kind(), FileKind::Symlink);
    assert_eq!(std::fs::read_link(f.root.join("cfg")).unwrap(), Path::new("cfg.toml"));

    let set = FsSetattr {
        path: f.path("cfg.toml"),
        mode: Some(0o600),
        size: Some(2),
        atime: None,
        mtime: Some(SetTime { kind: Some(set_time::Kind::UnixMs(42_000)) }),
    };
    let stat = within(f.client.fs_setattr(set)).await.unwrap();
    assert_eq!((stat.size, stat.mode & 0o777, stat.mtime_ms), (2, 0o600, Some(42_000)));
    assert_eq!(std::fs::read(f.root.join("cfg.toml")).unwrap(), b"x ");
    assert_eq!(std::fs::metadata(f.root.join("cfg.toml")).unwrap().permissions().mode() & 0o777, 0o600);
}

#[tokio::test]
async fn fr_x9j_glob_and_grep() {
    let f = start().await;
    std::fs::create_dir_all(f.root.join("src")).unwrap();
    std::fs::write(f.root.join("src/main.rs"), b"fn main() {\n    run();\n}\n").unwrap();
    std::fs::write(f.root.join("src/lib.rs"), b"pub fn run() {}\n").unwrap();
    std::fs::write(f.root.join("README.md"), b"run it\n").unwrap();

    let glob = FsGlob { root: f.path(""), pattern: "**/*.rs".into(), respect_ignore: true, limit: None };
    let mut found = within(f.client.fs_glob(glob.clone())).await.unwrap();
    found.paths.sort();
    assert_eq!(found.paths, [f.path("src/lib.rs"), f.path("src/main.rs")]);
    let one = within(f.client.fs_glob(FsGlob { limit: Some(1), ..glob })).await.unwrap();
    assert_eq!((one.paths.len(), one.truncated), (1, true));

    let grep = FsGrep { root: f.path(""), pattern: r"run\(\)".into(), glob: Some("*.rs".into()), respect_ignore: true, ..Default::default() };
    let mut matches = within(f.client.fs_grep(grep)).await.unwrap().matches;
    matches.sort_by(|a, b| a.path.cmp(&b.path));
    let lines: Vec<_> = matches.iter().map(|m| (m.path.as_str(), m.line)).collect();
    assert_eq!(lines, [(f.path("src/lib.rs").as_str(), 1), (f.path("src/main.rs").as_str(), 2)]);
}

// ---------------------------------------------------------------------------------------------
// Criterion 3: refusals.

#[tokio::test]
async fn fr_x9j_a_path_outside_the_roots_is_forbidden_for_every_kind() {
    let f = start().await;
    let secret = f.outside.join("secret.txt").display().to_string();
    let elsewhere = f.outside.join("new").display().to_string();
    let c = &f.client;
    let results = vec![
        ("stat", refusal(within(c.fs_stat(secret.clone())).await)),
        ("lstat", refusal(within(c.fs_lstat(secret.clone())).await)),
        ("list", refusal(within(c.fs_list(f.outside.display().to_string())).await)),
        ("read", refusal(within(c.fs_read(read_req(secret.clone(), 0, None, true))).await)),
        ("write", refusal(within(c.fs_write(FsWrite { path: elsewhere.clone(), ..Default::default() }, b"x")).await)),
        ("pwrite", refusal(within(c.fs_pwrite(secret.clone(), 0, b"x")).await)),
        ("mkdir", refusal(within(c.fs_mkdir(FsMkdir { path: elsewhere.clone(), ..Default::default() })).await)),
        ("remove", refusal(within(c.fs_remove(secret.clone(), false)).await)),
        ("rename", refusal(within(c.fs_rename(FsRename { from: secret.clone(), to: f.path("stolen"), overwrite: true })).await)),
        ("symlink", refusal(within(c.fs_symlink(f.path("escape"), secret.clone())).await)),
        ("readlink", refusal(within(c.fs_readlink(secret.clone())).await)),
        ("setattr", refusal(within(c.fs_setattr(FsSetattr { path: secret.clone(), mode: Some(0o777), ..Default::default() })).await)),
        ("glob", refusal(within(c.fs_glob(FsGlob { root: f.outside.display().to_string(), pattern: "*".into(), ..Default::default() })).await)),
        ("grep", refusal(within(c.fs_grep(FsGrep { root: f.outside.display().to_string(), pattern: "s".into(), ..Default::default() })).await)),
    ];
    for (kind, (code, errno)) in results {
        assert_eq!((code, errno.as_str()), (RefusalCode::ForbiddenPath, "EACCES"), "{kind}");
    }
    assert_eq!(std::fs::read(f.outside.join("secret.txt")).unwrap(), b"secret", "nothing outside changed");
    assert!(!f.outside.join("new").exists());
}

#[tokio::test]
async fn fr_x9j_a_missing_file_is_not_found() {
    let f = start().await;
    let (code, errno) = refusal(within(f.client.fs_stat(f.path("missing"))).await);
    assert_eq!((code, errno.as_str()), (RefusalCode::NotFound, "ENOENT"));
    let (code, _) = refusal(within(f.client.fs_read(read_req(f.path("missing"), 0, None, false))).await);
    assert_eq!(code, RefusalCode::NotFound);
}

// ---------------------------------------------------------------------------------------------
// Criterion 4: large reads and writes cross several chunks.

#[tokio::test]
async fn fr_x9j_a_large_read_streams_chunks_whose_offsets_follow_one_another() {
    let f = start().await;
    let data = pattern(3 * MAX_CHUNK + 1000);
    std::fs::write(f.root.join("big.bin"), &data).unwrap();

    let mut stream = open(&f, zstd(work::Kind::FsRead(read_req(f.path("big.bin"), 0, None, true)))).await;
    let Some(output::Kind::FileRead(head)) = stream.next().await else { panic!("no read head") };
    assert_eq!((head.len, head.size, head.eof), (data.len() as u64, data.len() as u64, true));
    let (mut got, mut frames) = (Vec::new(), 0);
    while (got.len() as u64) < head.len {
        let Some(output::Kind::FileChunk(chunk)) = stream.next().await else { panic!("no chunk") };
        assert_eq!(chunk.offset, got.len() as u64, "chunks follow one another");
        assert!(chunk.data.len() <= MAX_CHUNK);
        got.extend(chunk.data);
        frames += 1;
    }
    assert_eq!(frames, 4);
    assert_eq!(got, data);
    assert!(stream.next().await.is_none(), "the node finishes the stream after the last chunk");

    // The client collects the same bytes, from an offset too.
    let read = within(f.client.fs_read(read_req(f.path("big.bin"), 10, None, false))).await.unwrap();
    assert_eq!(read.data, data[10..]);
}

#[tokio::test]
async fn fr_x9j_a_large_write_and_pwrite_sent_in_chunks_leave_the_same_bytes() {
    let f = start().await;
    let data = pattern(3 * MAX_CHUNK + 77);
    let written = within(f.client.fs_write(FsWrite { path: f.path("big.bin"), ..Default::default() }, &data)).await.unwrap();
    assert_eq!(written.sha256, sha256_bytes(&data));
    assert_eq!(std::fs::read(f.root.join("big.bin")).unwrap(), data);

    let patch = pattern(2 * MAX_CHUNK + 3).into_iter().map(|b| b ^ 0xff).collect::<Vec<_>>();
    within(f.client.fs_pwrite(f.path("big.bin"), 100, &patch)).await.unwrap();
    let mut expected = data.clone();
    expected[100..100 + patch.len()].copy_from_slice(&patch);
    assert_eq!(std::fs::read(f.root.join("big.bin")).unwrap(), expected);
}

// ---------------------------------------------------------------------------------------------
// Criterion 5: a write whose inputs do not match its size changes nothing.

#[tokio::test]
async fn fr_x9j_a_write_with_too_few_or_too_many_bytes_changes_nothing() {
    let f = start().await;

    // Too many: one chunk past the size.
    let mut stream = open(&f, zstd(work::Kind::FsWrite(FsWrite { path: f.path("many"), size: 3, ..Default::default() }))).await;
    stream.chunk(0, b"four").await;
    assert_eq!(refused_code(stream.next().await), RefusalCode::BadRequest);
    assert!(!f.root.join("many").exists());

    // Too few: the server finishes its half after 2 of 3 bytes.
    let mut stream = open(&f, zstd(work::Kind::FsWrite(FsWrite { path: f.path("few"), size: 3, ..Default::default() }))).await;
    stream.chunk(0, b"ab").await;
    tokio::io::AsyncWriteExt::shutdown(&mut stream.send).await.unwrap();
    assert_eq!(refused_code(stream.next().await), RefusalCode::BadRequest);
    assert!(!f.root.join("few").exists());

    // A chunk out of place.
    std::fs::write(f.root.join("p.bin"), b"0123456789").unwrap();
    let mut stream = open(&f, zstd(work::Kind::FsPwrite(FsPwrite { path: f.path("p.bin"), offset: 2, size: 4 }))).await;
    stream.chunk(4, b"ab").await;
    assert_eq!(refused_code(stream.next().await), RefusalCode::BadRequest);
    assert_eq!(std::fs::read(f.root.join("p.bin")).unwrap(), b"0123456789");

    // Over the limit: refused before any byte is read.
    let mut stream = open(&f, zstd(work::Kind::FsWrite(FsWrite { path: f.path("huge"), size: MAX_WRITE + 1, ..Default::default() }))).await;
    assert_eq!(refused_code(stream.next().await), RefusalCode::TooLarge);
}

// ---------------------------------------------------------------------------------------------
// FR-X9c for file work: a changing kind sent again with its id returns the kept result.

#[tokio::test]
async fn fr_x9j_a_changing_kind_sent_again_with_its_id_returns_the_kept_result() {
    let f = start().await;
    let mkdir = |f: &Fixture| Work {
        kind: Some(work::Kind::FsMkdir(FsMkdir { path: f.path("once"), ..Default::default() })),
        context: Some(WorkContext { work_id: vec![9; 16], ..Default::default() }),
        ..Default::default()
    };
    let first = open(&f, mkdir(&f)).await.next().await;
    assert!(matches!(first, Some(output::Kind::FileStat(_))), "{first:?}");
    let again = open(&f, mkdir(&f)).await.next().await;
    assert_eq!(again, first, "not run again, so no EEXIST");
}

// ---------------------------------------------------------------------------------------------
// Ported from the node's HTTP file tests (`tests/node_api.rs`), which this work replaces.

fn s(path: impl AsRef<Path>) -> String {
    path.as_ref().display().to_string()
}

fn code<T: std::fmt::Debug>(result: Result<T, WorkError>) -> RefusalCode {
    refusal(result).0
}

fn errno<T: std::fmt::Debug>(result: Result<T, WorkError>) -> String {
    refusal(result).1
}

#[tokio::test]
async fn fr_x9j_write_needs_its_parent_leaves_no_temp_file_and_keeps_the_mode() {
    let f = start().await;
    let c = &f.client;
    let path = f.root.join("src/main.rs");
    let absent = |create_parents| FsWrite { path: s(&path), expect: Some(fs_write::Expect::Absent(Empty {})), create_parents, ..Default::default() };
    assert_eq!(code(within(c.fs_write(absent(false), b"fn main() {}\n")).await), RefusalCode::NotFound);
    within(c.fs_write(absent(true), b"fn main() {}\n")).await.unwrap();

    let names: Vec<_> = within(c.fs_list(s(f.root.join("src")))).await.unwrap().entries.into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["main.rs"], "no temporary file is left behind");

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    within(c.fs_write(FsWrite { path: s(&path), ..Default::default() }, b"#!/bin/sh\n")).await.unwrap();
    assert_eq!(within(c.fs_stat(s(&path))).await.unwrap().mode & 0o777, 0o755, "an atomic replace keeps the mode");
}

#[tokio::test]
async fn fr_x9j_glob_and_grep_follow_the_ignore_rules() {
    let f = start().await;
    let c = &f.client;
    std::fs::create_dir_all(f.root.join("src/nested")).unwrap();
    std::fs::create_dir_all(f.root.join("target")).unwrap();
    std::fs::write(f.root.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(f.root.join("src/a.rs"), "fn alpha() {}\n// TODO one\n").unwrap();
    std::fs::write(f.root.join("src/nested/b.rs"), "fn beta() {}\n// todo two\n").unwrap();
    std::fs::write(f.root.join("src/c.txt"), "TODO three\n").unwrap();
    std::fs::write(f.root.join("target/gen.rs"), "// TODO ignored\n").unwrap();

    let listing = within(c.fs_list(s(f.root.join("src")))).await.unwrap();
    let names: Vec<_> = listing.entries.iter().map(|e| (e.name.as_str(), e.kind())).collect();
    assert_eq!(names, [("a.rs", FileKind::File), ("c.txt", FileKind::File), ("nested", FileKind::Dir)]);

    let glob = |root: PathBuf, pattern: &str, respect_ignore| FsGlob { root: s(root), pattern: pattern.into(), respect_ignore, limit: None };
    let mut got = within(c.fs_glob(glob(f.root.clone(), "**/*.rs", true))).await.unwrap().paths;
    got.sort();
    assert_eq!(got, [s(f.root.join("src/a.rs")), s(f.root.join("src/nested/b.rs"))]);
    // `*` does not cross directories.
    assert_eq!(within(c.fs_glob(glob(f.root.join("src"), "*.rs", true))).await.unwrap().paths, [s(f.root.join("src/a.rs"))]);
    // Ignored files are skipped unless asked for.
    assert_eq!(within(c.fs_glob(glob(f.root.clone(), "**/*.rs", false))).await.unwrap().paths.len(), 3);

    let grep = |pattern: &str, glob: Option<&str>, ci: bool| FsGrep {
        root: s(&f.root),
        pattern: pattern.into(),
        glob: glob.map(Into::into),
        case_insensitive: ci,
        respect_ignore: true,
        limit: None,
    };
    let found = within(c.fs_grep(grep("TODO", None, false))).await.unwrap();
    let mut hits: Vec<_> = found.matches.iter().map(|m| (Path::new(&m.path).file_name().unwrap().to_str().unwrap().to_string(), m.line)).collect();
    hits.sort();
    assert_eq!(hits, [("a.rs".to_string(), 2), ("c.txt".to_string(), 1)]);

    let found = within(c.fs_grep(grep("todo", Some("*.rs"), true))).await.unwrap();
    assert_eq!(found.matches.len(), 2);
    assert!(found.matches.iter().all(|m| m.path.ends_with(".rs")));
    assert!(found.matches.iter().any(|m| m.text == "// todo two"));

    let mut one = grep("fn|TODO", None, false);
    one.limit = Some(1);
    let found = within(c.fs_grep(one)).await.unwrap();
    assert_eq!((found.matches.len(), found.truncated), (1, true));

    assert_eq!(code(within(c.fs_grep(grep("(", None, false))).await), RefusalCode::BadRequest);
}

#[tokio::test]
async fn fr_x9j_dotdot_symlink_escapes_and_relative_paths_are_refused() {
    let f = start().await;
    let c = &f.client;
    std::os::unix::fs::symlink(&f.outside, f.root.join("escape")).unwrap();
    let read = |path: PathBuf| read_req(s(path), 0, None, true);
    assert_eq!(code(within(c.fs_read(read(f.root.join("../outside/secret.txt")))).await), RefusalCode::ForbiddenPath);
    assert_eq!(code(within(c.fs_read(read(f.root.join("escape/secret.txt")))).await), RefusalCode::ForbiddenPath);
    assert_eq!(code(within(c.fs_list(s(f.root.join("escape")))).await), RefusalCode::ForbiddenPath);
    let planted = FsWrite { path: s(f.root.join("escape/new")), ..Default::default() };
    assert_eq!(code(within(c.fs_write(planted, b"x")).await), RefusalCode::ForbiddenPath);
    assert!(!f.outside.join("new").exists());
    assert_eq!(code(within(c.fs_read(read_req("relative/path".into(), 0, None, true))).await), RefusalCode::BadRequest);
}

/// The namespace and attribute operations the project mount needs (lstat, readlink, symlink,
/// mkdir, remove, rename, setattr, pwrite), their errno names, and the path policy on each.
#[tokio::test]
async fn fr_x9j_namespace_operations_for_the_mount() {
    let f = start().await;
    let c = &f.client;
    let root = &f.root;
    let mkdir = |path: PathBuf, parents, mode| FsMkdir { path: s(path), parents, mode };
    let rename = |from: PathBuf, to: PathBuf, overwrite| FsRename { from: s(from), to: s(to), overwrite };
    let write = |path: PathBuf, data: &'static [u8]| async move {
        within(c.fs_write(FsWrite { path: s(path), ..Default::default() }, data)).await.unwrap()
    };

    // mkdir: one level needs the parent; `parents` is mkdir -p and idempotent.
    assert_eq!(errno(within(c.fs_mkdir(mkdir(root.join("a/b"), false, None))).await), "ENOENT");
    let dir = within(c.fs_mkdir(mkdir(root.join("a/b"), true, Some(0o750)))).await.unwrap();
    assert_eq!((dir.kind(), dir.mode & 0o777), (FileKind::Dir, 0o750));
    assert!(dir.ino.is_some());
    within(c.fs_mkdir(mkdir(root.join("a/b"), true, None))).await.unwrap();
    let (code_, errno_) = refusal(within(c.fs_mkdir(mkdir(root.join("a/b"), false, None))).await);
    assert_eq!((code_, errno_.as_str()), (RefusalCode::Conflict, "EEXIST"));

    // pwrite: in place, at an offset, existing files only.
    write(root.join("a/f.txt"), b"hello world").await;
    let stat = within(c.fs_pwrite(s(root.join("a/f.txt")), 6, b"WORLD!")).await.unwrap();
    assert_eq!(stat.size, 12);
    assert_eq!(std::fs::read(root.join("a/f.txt")).unwrap(), b"hello WORLD!");
    assert_eq!(errno(within(c.fs_pwrite(s(root.join("a/missing")), 0, b"x")).await), "ENOENT");

    // setattr: truncate, chmod, utimes in one call.
    let at = |ms| Some(SetTime { kind: Some(set_time::Kind::UnixMs(ms)) });
    let set = FsSetattr { path: s(root.join("a/f.txt")), size: Some(5), mode: Some(0o600), atime: at(1_000_000_000_000), mtime: at(1_000_000_123_000) };
    let stat = within(c.fs_setattr(set)).await.unwrap();
    assert_eq!((stat.size, stat.mode & 0o777, stat.mtime_ms), (5, 0o600, Some(1_000_000_123_000)));
    assert_eq!(std::fs::read(root.join("a/f.txt")).unwrap(), b"hello");
    let now = FsSetattr { path: s(root.join("a/f.txt")), mtime: Some(SetTime { kind: Some(set_time::Kind::Now(Empty {})) }), ..Default::default() };
    assert!(within(c.fs_setattr(now)).await.unwrap().mtime_ms.unwrap() > 1_000_000_123_000);
    // Extending fills with zeros.
    let grow = FsSetattr { path: s(root.join("a/f.txt")), size: Some(8), ..Default::default() };
    assert_eq!(within(c.fs_setattr(grow)).await.unwrap().size, 8);
    assert_eq!(std::fs::read(root.join("a/f.txt")).unwrap(), b"hello\0\0\0");

    // symlink / readlink / lstat: the link itself, never followed, even when it points outside.
    let secret = f.outside.join("secret.txt");
    assert_eq!(code(within(c.fs_symlink(s(root.join("a/out")), s(&secret))).await), RefusalCode::ForbiddenPath);
    assert!(std::fs::symlink_metadata(root.join("a/out")).is_err());
    std::os::unix::fs::symlink(&secret, root.join("a/out")).unwrap();
    assert_eq!(within(c.fs_lstat(s(root.join("a/out")))).await.unwrap().kind(), FileKind::Symlink);
    assert_eq!(within(c.fs_readlink(s(root.join("a/out")))).await.unwrap().target, s(&secret));
    // stat follows it, so it is refused; reading through it too.
    assert_eq!(code(within(c.fs_stat(s(root.join("a/out")))).await), RefusalCode::ForbiddenPath);
    assert_eq!(errno(within(c.fs_read(read_req(s(root.join("a/out")), 0, None, false))).await), "EACCES");
    within(c.fs_symlink(s(root.join("a/rel")), "f.txt")).await.unwrap();
    assert_eq!(within(c.fs_readlink(s(root.join("a/rel")))).await.unwrap().target, "f.txt");
    assert_eq!(within(c.fs_stat(s(root.join("a/rel")))).await.unwrap().kind(), FileKind::File);
    assert_eq!(code(within(c.fs_symlink(s(f.outside.join("planted")), s(root.join("a/f.txt")))).await), RefusalCode::ForbiddenPath);

    // list reports entry modes without following links.
    let listing = within(c.fs_list(s(root.join("a")))).await.unwrap();
    let out = listing.entries.iter().find(|e| e.name == "out").unwrap();
    assert_eq!(out.kind(), FileKind::Symlink);
    assert!(out.mode.is_some() && out.ino.is_some());

    // rename: files, directories, overwrite control, and links move as links.
    within(c.fs_rename(rename(root.join("a/f.txt"), root.join("a/b/g.txt"), true))).await.unwrap();
    assert!(!root.join("a/f.txt").exists());
    assert_eq!(std::fs::read(root.join("a/b/g.txt")).unwrap(), b"hello\0\0\0");
    write(root.join("a/h.txt"), b"h").await;
    assert_eq!(errno(within(c.fs_rename(rename(root.join("a/h.txt"), root.join("a/b/g.txt"), false))).await), "EEXIST");
    within(c.fs_rename(rename(root.join("a/out"), root.join("a/out2"), true))).await.unwrap();
    assert!(std::fs::symlink_metadata(root.join("a/out2")).unwrap().file_type().is_symlink());
    assert!(secret.exists());
    assert_eq!(code(within(c.fs_rename(rename(root.join("a/h.txt"), f.outside.join("stolen"), true))).await), RefusalCode::ForbiddenPath);
    within(c.fs_rename(rename(root.join("a/b"), root.join("a/c"), true))).await.unwrap();
    assert!(root.join("a/c/g.txt").exists());

    // remove: a link (not its target), an empty dir, a non-empty dir only when recursive, never
    // a root.
    within(c.fs_remove(s(root.join("a/out2")), false)).await.unwrap();
    assert!(secret.exists());
    assert_eq!(errno(within(c.fs_remove(s(root.join("a/c")), false)).await), "ENOTEMPTY");
    within(c.fs_remove(s(root.join("a/c")), true)).await.unwrap();
    assert!(!root.join("a/c").exists());
    let (code_, errno_) = refusal(within(c.fs_remove(s(root.join("a/nope")), false)).await);
    assert_eq!((code_, errno_.as_str()), (RefusalCode::NotFound, "ENOENT"));
    assert_eq!(errno(within(c.fs_remove(s(root), true)).await), "EBUSY");
    assert!(root.exists());
    assert_eq!(code(within(c.fs_remove(s(&secret), false)).await), RefusalCode::ForbiddenPath);
    assert!(secret.exists());
}
