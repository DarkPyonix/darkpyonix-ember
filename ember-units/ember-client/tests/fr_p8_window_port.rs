//! The port a VS Code window keeps (SPEC FR-P8 (3), #1579): its unsaved text belongs to it.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use ember_client::app::open_windows::{hold_window_in, WindowKey, WindowKind, OPEN_WINDOWS_FILE, WINDOW_LOCKS_DIR};
use ember_client::app::window_port::{kept, kept_in, listen, Listen, PORTS};

fn scratch() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

fn key(folder: &str) -> WindowKey {
    WindowKey { kind: WindowKind::Vscode, computer: "node-a".into(), project: "p".into(), folder: folder.into() }
}

async fn open(lock: &std::fs::File, others: &HashSet<u16>) -> tokio::net::TcpListener {
    match listen(lock, others, Duration::ZERO).await.unwrap() {
        Listen::Open(listener) => listener,
        Listen::Taken(port) => panic!("{port} is taken"),
    }
}

#[tokio::test]
async fn fr_p8_windows_a_window_keeps_its_port_and_no_other_window_takes_it() {
    let dir = scratch();
    let record = dir.path().join(OPEN_WINDOWS_FILE);
    let lock = hold_window_in(&record, &key("/a")).unwrap().unwrap();
    assert_eq!(kept(&lock), None);
    let port = open(&lock, &HashSet::new()).await.local_addr().unwrap().port();
    assert!(PORTS.contains(&port), "{port}");
    drop(lock);

    // The next helper of the window, and the next.
    for _ in 0..2 {
        let lock = hold_window_in(&record, &key("/a")).unwrap().unwrap();
        assert_eq!(kept(&lock), Some(port));
        assert_eq!(open(&lock, &HashSet::new()).await.local_addr().unwrap().port(), port);
    }

    assert_eq!(kept_in(&dir.path().join(WINDOW_LOCKS_DIR)), HashSet::from([port]));
    // With every other port kept by some window, the one left is the one taken.
    let free = if port == *PORTS.start() { port + 1 } else { port - 1 };
    let others: HashSet<u16> = PORTS.filter(|p| *p != free).collect();
    let other = hold_window_in(&record, &key("/b")).unwrap().unwrap();
    match listen(&other, &others, Duration::ZERO).await {
        Ok(Listen::Open(l)) => assert_eq!(l.local_addr().unwrap().port(), free),
        Ok(Listen::Taken(p)) => panic!("{p} was not kept by this window"),
        Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::AddrInUse, "it gives up rather than take a kept port"),
    }
}

#[tokio::test]
async fn fr_p8_windows_a_port_another_program_holds_is_waited_for_and_stays_kept() {
    let dir = scratch();
    let record = dir.path().join(OPEN_WINDOWS_FILE);
    let lock = hold_window_in(&record, &key("/a")).unwrap().unwrap();
    let none = HashSet::new();
    let holder = open(&lock, &none).await;
    let port = holder.local_addr().unwrap().port();

    let started = Instant::now();
    let found = listen(&lock, &none, Duration::from_millis(400)).await.unwrap();
    assert!(matches!(found, Listen::Taken(p) if p == port), "{found:?}");
    assert!(started.elapsed() >= Duration::from_millis(400), "it was tried again before asking");
    assert_eq!(kept(&lock), Some(port), "the window keeps its port");

    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(holder);
    });
    match listen(&lock, &none, Duration::from_secs(20)).await.unwrap() {
        Listen::Open(l) => assert_eq!(l.local_addr().unwrap().port(), port, "it opens as soon as the port is free"),
        Listen::Taken(p) => panic!("{p} was freed"),
    }
    release.await.unwrap();
}

#[tokio::test]
async fn fr_p8_windows_a_damaged_lock_file_gets_a_new_port() {
    let dir = scratch();
    let record = dir.path().join(OPEN_WINDOWS_FILE);
    drop(hold_window_in(&record, &key("/a")).unwrap());
    let file = std::fs::read_dir(dir.path().join(WINDOW_LOCKS_DIR)).unwrap().next().unwrap().unwrap().path();
    for text in ["", "not a port", "80", "99999999999999999999"] {
        std::fs::write(&file, text).unwrap();
        let lock = hold_window_in(&record, &key("/a")).unwrap().unwrap();
        let port = open(&lock, &HashSet::new()).await.local_addr().unwrap().port();
        assert!(PORTS.contains(&port), "{text:?}: {port}");
        assert_eq!(kept(&lock), Some(port), "{text:?}");
    }
}
