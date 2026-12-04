//! FR-X1 (#521): denied paths inside a root are refused through the node's file work (SPEC
//! `FR-X9j`) exactly like paths outside the roots. The policy is not a sandbox; this only narrows
//! the file operations.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use ember_network::transport::mem::MemNetwork;
use ember_network::transport::{Dialer, PeerGate};
use ember_network::work::client::{WorkClient, WorkError};
use ember_network::work::{FsGlob, FsGrep, FsRead, FsWrite, RefusalCode};
use ember_node::api::Node;
use ember_node::config::NodeConfig;
use ember_node::work as node_work;

const TOKEN: &str = "test-token";

struct Fx {
    c: WorkClient,
    root: PathBuf,
    denied: PathBuf,
    outside: PathBuf,
    _net: MemNetwork,
    _dir: tempfile::TempDir,
}

async fn start() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("root");
    let denied = root.join(".ember");
    let outside = base.join("outside");
    std::fs::create_dir_all(denied.join("sub")).unwrap();
    std::fs::create_dir_all(root.join(".ember-other")).unwrap();
    std::fs::create_dir_all(root.join("work")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(denied.join("token"), "s3cret needle").unwrap();
    std::fs::write(denied.join("sub/deep"), "needle").unwrap();
    std::fs::write(root.join(".ember-other/ok"), "needle").unwrap();
    std::fs::write(root.join("work/ok"), "needle").unwrap();
    std::fs::write(outside.join("secret"), "needle").unwrap();
    let node = Node::new(NodeConfig::new(TOKEN, vec![root.clone()]).with_denied(vec![denied.clone()])).unwrap();
    let net = MemNetwork::new();
    let (node_t, server_t) = (net.transport(), net.transport());
    let gate = PeerGate::allow_list([server_t.peer_id()]);
    gate.attach(&node_t);
    tokio::spawn(node_work::serve(&node_t, node, gate).unwrap());
    let c = WorkClient::new(Dialer::new(server_t), node_t.peer_id());
    Fx { c, root, denied, outside, _net: net, _dir: dir }
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future).await.expect("timed out")
}

fn s(path: impl AsRef<Path>) -> String {
    path.as_ref().display().to_string()
}

fn read(path: impl AsRef<Path>) -> FsRead {
    FsRead { path: s(path), offset: 0, len: None, hash: true }
}

fn write(path: impl AsRef<Path>) -> FsWrite {
    FsWrite { path: s(path), ..Default::default() }
}

fn grep_req(root: &Path) -> FsGrep {
    FsGrep { root: s(root), pattern: "needle".into(), glob: None, case_insensitive: false, respect_ignore: false, limit: None }
}

fn glob_req(root: &Path, pattern: &str) -> FsGlob {
    FsGlob { root: s(root), pattern: pattern.into(), respect_ignore: false, limit: None }
}

/// (code, errno, message with `path` removed)
fn refusal<T>(r: Result<T, WorkError>, path: &Path) -> (RefusalCode, String, String) {
    match r {
        Ok(_) => panic!("expected a refusal for {path:?}"),
        Err(WorkError::Refused { code, message, errno, .. }) => (code, errno, message.replace(path.to_str().unwrap(), "<path>")),
        Err(e) => panic!("{e:?}"),
    }
}

#[tokio::test]
async fn fr_x1_policy_denied_refuses_every_file_operation_like_outside_roots() {
    let f = start().await;
    let c = &f.c;
    let token = f.denied.join("token");
    let secret = f.outside.join("secret");
    let want = refusal(within(c.fs_read(read(&secret))).await, &secret);
    assert_eq!((want.0, want.1.as_str()), (RefusalCode::ForbiddenPath, "EACCES"));

    assert_eq!(refusal(within(c.fs_read(read(&token))).await, &token), want);
    assert_eq!(refusal(within(c.fs_stat(s(&token))).await, &token), want);
    assert_eq!(refusal(within(c.fs_stat(s(&f.denied))).await, &f.denied), want);
    assert_eq!(refusal(within(c.fs_list(s(&f.denied))).await, &f.denied), want);
    assert_eq!(refusal(within(c.fs_list(s(f.denied.join("sub")))).await, &f.denied.join("sub")), want);
    let new = f.denied.join("new");
    assert_eq!(refusal(within(c.fs_write(write(&new), b"x")).await, &new), want);
    let deep = f.denied.join("missing/dir/new");
    assert_eq!(refusal(within(c.fs_write(write(&deep), b"x")).await, &deep), want);
    assert!(!new.exists() && !f.denied.join("missing").exists());
    assert_eq!(refusal(within(c.fs_glob(glob_req(&f.denied, "**/*"))).await, &f.denied), want);
    assert_eq!(refusal(within(c.fs_grep(grep_req(&f.denied))).await, &f.denied), want);
    assert_eq!(refusal(within(c.fs_grep(grep_req(&token))).await, &token), want);
}

#[tokio::test]
async fn fr_x1_policy_denied_siblings_and_prefix_lookalikes_are_allowed() {
    let f = start().await;
    let c = &f.c;
    assert!(within(c.fs_read(read(f.root.join("work/ok")))).await.is_ok());
    assert!(within(c.fs_read(read(f.root.join(".ember-other/ok")))).await.is_ok());
    assert!(within(c.fs_list(s(&f.root))).await.is_ok());
    assert!(within(c.fs_write(write(f.root.join(".ember-other/new")), b"x")).await.is_ok());
    let hits = within(c.fs_grep(grep_req(&f.root))).await.unwrap();
    // A search over the root finds the allowed files and never reads inside the denied dir.
    assert!(hits.matches.iter().any(|m| m.path == s(f.root.join("work/ok"))));
    assert!(hits.matches.iter().any(|m| m.path == s(f.root.join(".ember-other/ok"))));
    assert!(hits.matches.iter().all(|m| !Path::new(&m.path).starts_with(&f.denied)), "{hits:?}");
    let found = within(c.fs_glob(glob_req(&f.root, "**/*"))).await.unwrap();
    assert!(found.paths.contains(&s(f.root.join("work/ok"))));
    assert!(found.paths.iter().all(|p| !Path::new(p).starts_with(&f.denied)), "{found:?}");
}

#[tokio::test]
async fn fr_x1_policy_denied_symlink_into_the_denied_dir_and_dotdot_are_refused() {
    let f = start().await;
    let c = &f.c;
    std::os::unix::fs::symlink(&f.denied, f.root.join("work/link")).unwrap();
    std::os::unix::fs::symlink(f.denied.join("token"), f.root.join("work/tlink")).unwrap();
    let secret = f.outside.join("secret");
    let want = refusal(within(c.fs_read(read(&secret))).await, &secret);

    for p in [f.root.join("work/link/token"), f.root.join("work/tlink"), f.root.join("work/../.ember/token")] {
        assert_eq!(refusal(within(c.fs_read(read(&p))).await, &p), want, "{p:?}");
    }
    let p = f.root.join("work/link");
    assert_eq!(refusal(within(c.fs_list(s(&p))).await, &p), want);
    let p = f.root.join("work/link/new");
    assert_eq!(refusal(within(c.fs_write(write(&p), b"x")).await, &p), want);
    assert!(!f.denied.join("new").exists());
}

#[tokio::test]
async fn fr_x1_policy_denied_entry_is_not_listed_in_its_parent() {
    let f = start().await;
    let names: Vec<String> = within(f.c.fs_list(s(&f.root))).await.unwrap().entries.into_iter().map(|e| e.name).collect();
    assert!(!names.iter().any(|n| n == ".ember"), "the denied entry is hidden: {names:?}");
    assert!(names.iter().any(|n| n == ".ember-other"), "{names:?}");
    assert!(names.iter().any(|n| n == "work"), "{names:?}");
    // glob hides it too (the same claim: the exclusion is not revealed).
    let g = within(f.c.fs_glob(glob_req(&f.root, "**"))).await.unwrap();
    assert!(g.paths.iter().all(|p| !Path::new(p).starts_with(&f.denied)), "{:?}", g.paths);
}

#[test]
fn fr_x1_policy_denied_relative_entry_refuses_the_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let r = Node::new(NodeConfig::new(TOKEN, vec![dir.path().to_path_buf()]).with_denied(vec![PathBuf::from("rel/.ember")]));
    assert!(r.is_err(), "a relative denied entry must not be dropped silently");
}
