//! The port a VS Code window opens on (SPEC `FR-P8` (3), #1579). The workbench keeps the backup of
//! unsaved text in the browser's storage, which belongs to one origin, the port included, so a
//! window comes back on the port it had. The port is kept in the window's lock file
//! ([`crate::app::open_windows::hold_window`]), which only the process that shows the window writes.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;

use tokio::net::TcpListener;

/// Where a window's port comes from: below the ranges the systems give to outgoing connections
/// (32768 up on Linux, 49152 up on macOS and Windows), so one is seldom taken later.
pub const PORTS: std::ops::RangeInclusive<u16> = 20_000..=29_999;
/// How long a kept port that is in use is tried again.
pub const TAKEN_WAIT: Duration = Duration::from_secs(5);
const TRY_AGAIN: Duration = Duration::from_millis(100);
/// How many ports a window with none yet tries.
const FIRST_TRIES: usize = 50;

/// The port kept in a window's lock file.
pub fn kept(mut lock: &File) -> Option<u16> {
    let mut text = String::new();
    lock.seek(SeekFrom::Start(0)).ok()?;
    lock.take(16).read_to_string(&mut text).ok()?;
    text.trim().parse().ok().filter(|port| PORTS.contains(port))
}

fn keep(mut lock: &File, port: u16) -> io::Result<()> {
    lock.seek(SeekFrom::Start(0))?;
    lock.set_len(0)?;
    lock.write_all(port.to_string().as_bytes())
}

/// The ports the windows with a lock file in `dir` keep. A window that is open may not be readable
/// here (Windows), and its port is in use anyway.
pub fn kept_in(dir: &Path) -> HashSet<u16> {
    let Ok(files) = std::fs::read_dir(dir) else { return HashSet::new() };
    files.flatten().filter_map(|f| File::open(f.path()).ok()).filter_map(|f| kept(&f)).collect()
}

/// What [`listen`] found.
#[derive(Debug)]
pub enum Listen {
    Open(TcpListener),
    /// Another program holds the window's port.
    Taken(u16),
}

async fn bind(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await
}

/// In use, or in a range Windows keeps for itself.
fn is_taken(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied)
}

/// A loopback listener for the window that holds `lock`: on its kept port, tried again for `wait`
/// while it is in use, or on a new one of [`PORTS`] outside `others`, which is then kept.
pub async fn listen(lock: &File, others: &HashSet<u16>, wait: Duration) -> io::Result<Listen> {
    if let Some(port) = kept(lock) {
        let give_up = tokio::time::Instant::now() + wait;
        loop {
            match bind(port).await {
                Ok(listener) => return Ok(Listen::Open(listener)),
                Err(e) if !is_taken(&e) => return Err(e),
                Err(_) if tokio::time::Instant::now() >= give_up => return Ok(Listen::Taken(port)),
                Err(_) => tokio::time::sleep(TRY_AGAIN).await,
            }
        }
    }
    let (listener, port) = listen_new(others).await?;
    keep(lock, port)?;
    Ok(Listen::Open(listener))
}

/// A listener on a free port of [`PORTS`] outside `others`, and the port.
pub async fn listen_new(others: &HashSet<u16>) -> io::Result<(TcpListener, u16)> {
    for _ in 0..FIRST_TRIES {
        let mut random = [0u8; 2];
        getrandom::fill(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
        let port = PORTS.start() + u16::from_ne_bytes(random) % (PORTS.end() - PORTS.start() + 1);
        if others.contains(&port) {
            continue;
        }
        match bind(port).await {
            Ok(listener) => return Ok((listener, port)),
            Err(e) if is_taken(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AddrInUse, format!("no free port from {} to {}", PORTS.start(), PORTS.end())))
}

/// A listener on `port`, or `None` while another program holds it.
pub async fn listen_on(port: u16) -> io::Result<Option<TcpListener>> {
    match bind(port).await {
        Ok(listener) => Ok(Some(listener)),
        Err(e) if is_taken(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// A listener on any port, for one run: nothing is kept.
pub async fn listen_anywhere() -> io::Result<TcpListener> {
    bind(0).await
}
