//! FR-W4e (INTENT D71, #1453): the server's own node accepts the working folder of every session
//! on this computer, beside `$HOME`, and keeps refusing the denied paths inside such a folder.
//!
//! The real local node, through `Computers::work(LOCAL)` as the file relay and project Git use it.
#![cfg(unix)]

#[path = "compose/mod.rs"]
mod compose;

use ember_network::work::{FsRead, RefusalCode};
use ember_server::agents::AgentKind;
use ember_server::computers::{self, Computers, Registry};
use ember_server::store::Store;

#[tokio::test]
async fn fr_w4e_a_session_folder_outside_home_is_served_by_the_local_node() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let (home, volume) = (base.join("home"), base.join("volume"));
    let (work, other) = (volume.join("work"), volume.join("other"));
    // The server data dir is inside the session folder here: it stays refused.
    let data = work.join(".ember-data");
    for d in [&home, &work, &other, &data] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(work.join("readme.txt"), "hello").unwrap();
    std::fs::write(other.join("readme.txt"), "other").unwrap();
    std::fs::write(data.join("server-token"), "SERVER-TOKEN").unwrap();
    // The only test in this binary, so setting the environment here is race free.
    std::env::set_var("HOME", &home);
    std::env::set_var("EMBER_DATA_DIR", &data);
    std::env::remove_var("EMBER_OSE_DATA_DIR");

    let store = std::sync::Arc::new(Store::open_in_memory().unwrap());
    let computers = compose::composed(Computers::new(Registry::new(store.clone()), computers::default_connector()), Default::default());
    let s = |p: &std::path::Path| p.display().to_string();
    let read = |p: &std::path::Path| FsRead { path: s(p), offset: 0, len: None, hash: true };

    // No session there yet: outside `$HOME` is refused.
    let c = computers.work(computers::LOCAL).unwrap();
    let e = c.fs_read(read(&work.join("readme.txt"))).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::ForbiddenPath), "{e:?}");

    // A session whose working folder is there, made after the node started.
    store.create_session("p", AgentKind::Scripted, &s(&work), None, "t").unwrap();
    let c = computers.work(computers::LOCAL).unwrap();
    assert!(c.fs_read(read(&work.join("readme.txt"))).await.is_ok(), "the session folder is served");
    assert!(c.fs_list(s(&work)).await.is_ok());
    // Its sibling and its parent are not.
    for p in [other.join("readme.txt"), volume.clone()] {
        let e = c.fs_stat(s(&p)).await.unwrap_err();
        assert_eq!(e.code(), Some(RefusalCode::ForbiddenPath), "{p:?}");
    }
    // The data dir inside it stays denied.
    let e = c.fs_read(read(&data.join("server-token"))).await.unwrap_err();
    assert_eq!(e.code(), Some(RefusalCode::ForbiddenPath), "{e:?}");
    assert_eq!(compose::local_starts(&computers), 1, "one node, its roots grew");
}
